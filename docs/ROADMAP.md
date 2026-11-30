# RGView — Build Roadmap

RGView is a free, open-source image viewer for home photography and image-creation enthusiasts,
written in Rust with the Slint UI toolkit. The full requirements are in `docs/SPEC.md`; requirement
IDs below (for example `PRO-PAN-04`, `AT-05`) refer to that file.

## How to work through this roadmap

- Work one phase at a time, in order. Do not start a phase until the maintainer has tested and approved the
  previous one on the test PC (Windows 11).
- Each phase ends with a **Maintainer checks** list. Claude Code runs the automated tests; the maintainer does the
  hands-on checks and says "approved" or lists fixes.
- Once a feature or screen is approved, it stays as it is. Later phases add to it; they do not
  redesign it unless the maintainer asks.
- Tick each item (`[x]`) as it is finished, and add a dated line to the phase's **Log**.

---

## Phase 0 — Foundations and main-window layout

Goal: an empty but real app that starts reliably, saves settings, and shows the main-window layout
for the maintainer to approve before any viewing code is written.

- [x] Cargo workspace with five crates: `rgview-app`, `rgview-core`, `rgview-codecs`,
      `rgview-render`, `rgview-platform` (RUST-01). Edition 2024, stable Rust.
- [x] `#![forbid(unsafe_code)]` in every crate except `rgview-platform` (RUST-04).
- [x] GitHub Actions CI: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`,
      `cargo deny check` on Windows, macOS and Linux (RUST-06). Add `deny.toml` with a
      GPLv3-compatible licence allow-list.
- [x] Renderer fallback: GPU first; if the previous launch never reached its first frame, start on
      OpenGL (FemtoVG) and say so; software renderer last; a Renderer setting overrides (RUST-02).
- [x] Settings service: `rgview.json` in the per-OS folder, defaults, atomic save, `.bad` recovery,
      upgrade prompt (CFG-01 to CFG-06, NFR-REL-01).
- [x] `--log` diagnostic log, rolling 5 MB × 3 (NFR-LOG-01).
- [x] `enum Command` and a single dispatcher on the UI thread (section 3.2, ARCH-02).
- [x] Main window layout with placeholder content: toolbar, image area, gallery strip, status bar,
      menu. Light, dark and follow-system themes.

**Maintainer checks**
- App starts on the test PC; also starts when forced to OpenGL and to software rendering.
- Main-window layout, toolbar buttons and menu structure look right. **Approve the layout here.**
- Deleting a closing brace in `rgview.json` gives one notice and the app still opens (AT-09).

**Log**
- 2026-11-25: Phase 0 built. 46 unit tests, clippy, fmt and `cargo deny` pass locally. CI workflow
  written but not yet run (no GitHub remote yet).
- 2026-11-25: `rgview-app` uses `#![deny(unsafe_code)]` instead of `forbid`: Slint's generated code
  needs a local `allow(unsafe_code)`, which `forbid` rejects. CI checks our sources never use
  `allow(unsafe_code)`. Waiting for the maintainer's OK.
- 2026-11-25: GPU renderer is FemtoVG on wgpu (Skia is C++, ruled out by the C-library rule). On
  the test PC wgpu on Vulkan crashes in the Intel driver (igvk64.dll 30.0.101.1339); fallback to
  OpenGL worked. On Windows the GPU renderer now asks for Direct3D 12, which works on the test PC.
- 2026-11-25: CFG-06 (settings folder shown in Settings → General) waits for the Settings window in
  Phase 5. Forced Dark/Light does not recolour the native Windows title bar and menu bar (Slint 1.19
  has no public API for it); Follow System does.
- 2026-11-25: Release build, first frame after about 1.2 s on GPU and OpenGL on the test PC (mostly
  graphics driver start-up). Phase 1's 600 ms target needs attention.
- 2026-11-25: The maintainer approved Phase 0 and the layout. `deny(unsafe_code)` in `rgview-app` approved;
  dark native title/menu bar deferred to Phase 5; renderer stays in the status bar until Phase 7.
  Startup to be measured cold (after reboot) and warm, plus time to first image, before deciding
  on the 600 ms target.

---

## Phase 1 — Open, view and browse

Goal: a usable everyday viewer for JPEG and PNG.

- [x] Open by command line, drag-and-drop, File → Open, and paste from clipboard (section 4.2).
- [x] Decode `.jpg`, `.jpeg`, `.png` off the UI thread (RUST-03) with `image::Limits` and
      `catch_unwind` (RUST-05).
- [x] Folder enumeration restricted to supported extensions (FMT-01); sort by name (natural order),
      date modified, file size; ascending or descending.
- [x] Next/previous, first/last, go to number, next/previous folder.
- [x] Zoom modes: Fit to window, actual size (100%), Lock zoom. Cursor-anchored zoom (PRO-PAN-04).
      Clamped panning (PRO-PAN-01).
- [x] Gallery thumbnail strip; click to jump.
- [x] Preload two images either side; cancel stale decodes on navigation.
- [x] Tiled rendering for very large images (512 px tiles).

**Maintainer checks**
- Browse a folder of a few hundred phone and camera JPEGs: next image feels instant.
- AT-01 (clamped zoom at a corner).
- Open a very large PNG or JPEG without the app stalling.
- Performance targets in the NFR table: first image after launch on the GPU and OpenGL renderers
  ≤ 1.5 s warm and ≤ 2 s cold, Software ≤ 600 ms; preloaded next image ≤ 50 ms; 60 fps pan and
  zoom on GPU and OpenGL at full screen.
- Touchpad scroll and pinch zoom on OpenGL.

**Log**
- 2026-11-25: The maintainer's decisions: File → Open uses the `rfd` crate (pure-Rust XDG portal on Linux,
  no GTK). Next/Previous stop at the ends of a folder rather than wrapping.
- 2026-11-25: Build memory: The test PC ran low on memory during a build. Now `.cargo/config.toml`
  sets `jobs = 2`, and only the image crates are optimised in debug builds. Peak build memory
  about 2.3 GB (debug, 6.8 min clean) and 2.4 GB (release, 9.8 min); at least 3.8 GB stayed free.
- 2026-11-25: Phase 1 built. 90 unit tests, clippy, fmt and `cargo deny` pass. Checked by driving
  the release build on the test PC: open folder or file from the command line, natural sort, damaged
  file shows an error, Next/Previous/First/Last/Go to, stop at folder ends, next folder (skips
  folders without images), wheel zoom, Fit/100%, clamped panning (AT-01), gallery thumbnails and
  scrolling, pasting a copied file, a 96 MP PNG. Works on GPU, OpenGL and Software renderers.
- 2026-11-25: Not checked by Claude (needs a person): drag-and-drop from Explorer, the File → Open
  dialog, pasting copied pixels (opens as "Pasted image", not saved), Lock Zoom, sort menus.
- 2026-11-25: Measured (release, warm, the test PC): preloaded next image 42–50 ms on all three
  renderers; 12 MP JPEG decode 170–310 ms; 96 MP PNG decode 975 ms. First image on screen after
  launch: GPU about 1.8 s, OpenGL 1.6 s, Software 0.44 s; GPU/OpenGL time is mostly graphics
  driver start-up. Cold-start figures still to be measured by the maintainer with
  `tools\measure-startup.ps1`.
- 2026-11-25: The maintainer's cold start (7 min after reboot, GPU): first frame 1,448 ms, first image
  1,932 ms; warm: 1,060 / 1,453 ms. Startup changed so the folder scan and first decode start
  before the window opens. Most of the remaining time is the GPU renderer's first frame (about
  0.9 s of wgpu set-up) and Windows resizing the window as it appears. The UI thread only picks
  up the decoded image after those, so the gain was small (about 0.1 s).
- 2026-11-25: Fixed: continuous dragging or wheel-zooming showed almost no updates (every render
  was out of date on arrival and dropped). Now any newer render is shown.
- 2026-11-25: Fixed: smooth resizing premultiplied the alpha of the whole source image for every
  512 px tile (about 430 ms per frame for 24 MP at 100%). Opaque images now skip alpha handling;
  transparent ones copy just the tile's area first. Preloaded next image now on screen in
  27–35 ms (GPU, Fit, 12–24 MP), including drawing the frame. The earlier 42–50 ms figure
  stopped before the frame was drawn.
- 2026-11-25: Frame rate, full screen, 24 MP JPEG, drag and wheel at 100% and 400%:
  Software 20–30 image updates/s, GPU 14–26. Neither reaches the 60 fps NFR. The limit is
  RGView's CPU resizing (25–50 ms per full-screen frame) plus copying the frame to Slint; on GPU
  the frame upload to the graphics card adds to that. Needs a design change; see report to the maintainer.
- 2026-11-25: Decode of a 24 MP JPEG: read 4 ms, decode 184 ms, RGB→RGBA 45 ms, pyramid 122 ms
  (355 ms total alone; 550–600 ms with four decodes at once). Reduced-size JPEG decoding
  (jpeg-decoder, tried in a throwaway benchmark only) saves 23–28% of decode time. Neighbouring
  images are decoded twice, once for the preload and once for the gallery thumbnail.
- 2026-11-25: Design notes: Fit to window never enlarges images smaller than the window. Pixels
  show as sharp squares from 200% zoom up. While an image is narrower than the window it stays
  centred, so wheel zoom anchors on the cursor only once the image fills the window (free panning
  in Phase 4 changes this). Sort by date taken waits for EXIF in Phase 2. On macOS the cache uses
  a fixed 1 GB until free-memory reporting is added there.
- 2026-11-25: The maintainer's decisions on performance:
  - **Startup target:** the 600 ms target is replaced. First image on the GPU renderer ≤ 1.5 s
    warm and ≤ 2 s cold; Software ≤ 600 ms. 60 fps pan and zoom stays, on GPU at full screen.
    SPEC.md section 8 updated to match.
  - **Pan and zoom on the graphics card:** with GPU and OpenGL, each pyramid level is uploaded
    once as a Slint image and Slint's Image element scales and positions it, with pixelated
    drawing from 200%. Levels over 8192 px a side go up as 4096 px tiles that overlap by 2 px.
    The Software renderer keeps the CPU path.
  - **Window shown once its first frame has the photo,** or 300 ms after start at the latest.
  - **Decode improvements:**
    - The pyramid is built after the first image is on screen.
    - Halving runs on all cores, with a faster path for opaque images.
    - RGB→RGBA conversion runs on all cores.
    - A gallery thumbnail of an image already being decoded comes from that decode.
    - RGB is not passed to the GPU: femtovg's wgpu backend has no RGB texture and would convert
      on the UI thread at every upload.
  - **Renderer fallback:** a clean-exit marker is written on normal close. A launch now falls
    back only if the previous one neither drew a frame nor closed normally.
- 2026-11-25: Start-up findings:
  - Slint's winit backend runs cross-thread callbacks (`invoke_from_event_loop`) only after the
    window's first frame. Before the window is shown it runs single-shot timers, but not
    repeating ones. Worker results now go through a queue that a chain of single-shot timers
    empties until the first frame.
  - Slint's own set-up blocks the UI thread early in the event loop: about 0.3 s on GPU and
    1.3 s on OpenGL (the OpenGL context is created there, not in `show()`). The 300 ms wait for
    the photo is therefore counted from when the folder list reaches the UI thread. A 1 s
    backstop covers a folder that is slow to list.
  - Preloads and thumbnails now wait until the first frame. Decoding them during the GPU
    renderer's set-up made the first frame about 0.4 s later.
- 2026-11-25: Measured after these changes (release, warm, PC hot from builds, 12 MP JPEG). The
  photo is now in the first frame on every renderer:

  | Renderer | First image |
  | --- | --- |
  | GPU | 1.74–1.86 s |
  | OpenGL | 1.35–1.42 s |
  | Software | about 0.24 s |

  The old build measured 2.04–2.12 s on GPU under the same conditions. Cold start still to be
  measured by the maintainer.
- 2026-11-25: Frame rate after the change: full screen, 24 MP JPEG, input every 8 ms (drag) and
  16.7 ms (wheel), frames per second from Slint's counter:

  | Test | GPU | OpenGL | Software |
  | --- | --- | --- | --- |
  | Drag at 100% | 42–54 | 58–60 | 29–40 |
  | Wheel zoom around 100% | stops drawing after about 1 s | 58 | 33–34 |
  | Drag at 400% | 46–52 | 59–60 | 18–26 |
  | Wheel zoom around 400% | 0 | 58 | 32–36 |

  On GPU (femtovg-wgpu), sustained wheel input at the screen's refresh rate starves drawing:
  Windows delivers repaints only when no input is waiting, and Slint presents wgpu frames in
  step with the screen. Each frame takes 1–2 ms to draw, so drawing itself is not the limit.
  With input at about 32 per second, GPU kept up (32–33 fps). Custom wgpu textures would not
  change this.
- 2026-11-25: Preloaded next image (24 MP, Fit, maximised, key press to frame drawn): GPU
  33–45 ms, OpenGL 29–33 ms, Software 23–27 ms to hand-over. On GPU and OpenGL: copy level
  to Slint buffer 6–9 ms, then upload and draw 17–35 ms.
- 2026-11-25: Decode of a 24 MP JPEG alone: decode about 175 ms, RGB→RGBA 18 ms (was 45),
  pyramid 12–14 ms (was 122), about 220 ms in all (was 355). With four at once: RGB→RGBA
  30–40 ms, pyramid 46–53 ms, 340–380 ms in all (was 550–600).
- 2026-11-25: The maintainer's decisions on renderers:
  - **Order:** OpenGL → GPU → Software on Windows; GPU (Metal) first on macOS; Linux stays GPU
    first until it can be tested. RUST-02 in SPEC.md and CLAUDE.md updated. A Renderer setting
    picks the first renderer; the others follow in the platform's order, and Software is always
    last. The test PC starts on OpenGL from the next launch.
  - **OpenGL targets:** the same as GPU: first image ≤ 1.5 s warm and ≤ 2 s cold, 60 fps pan
    and zoom. SPEC.md section 8 updated.
  - **The 300 ms wait** counted from when the folder list arrives, with a 1 s backstop, is
    accepted.
  - **Slint issue:** the GPU renderer's frame pacing under wheel input to be reported to the
    Slint project, after the maintainer has seen the text.
  - Phase 1 committed as "Phase 1 (awaiting approval)" while the maintainer tests.
- 2026-11-25: GPU wheel stall looked at again before reporting it to Slint. No existing report
  on slint-ui/slint; winit#4656 (open) describes the same `WM_PAINT` mechanism. The stall is
  intermittent, not constant: in RGView, wheel events are still handled at 60 a second while no
  frames are drawn, in three of eight 5-second wheel phases (one of them throughout). A minimal Slint 1.19.1 example
  (a separate project, not in this repository) with the same window, image, zoom and input did
  not stall in any run, so something else in RGView is part of the cause. Written up as a known
  issue in `docs/known-issues/gpu-frame-pacing.md`; not reported upstream.
- 2026-11-25: **Known issue, parked (the maintainer's decision):** on the GPU renderer on Windows, wheel
  zoom can stop drawing for seconds. OpenGL is the default on Windows and is not affected, so
  RGView is not being stripped down to find the cause. One more test in the minimal example: a
  background thread calling `invoke_from_event_loop` 60 or 120 times a second during the wheel
  input (standing in for decode and preload results) did not cause a stall either (58–60 fps,
  four runs). RGView's start-up workaround for background results (the 4 ms timer chain) stops
  at the first frame, so it is not active during the stall. Revisit if Windows users need the
  GPU renderer, or if a later Slint release changes wgpu frame pacing.
- 2026-11-25: The maintainer approved Phase 1. The GPU wheel stall stays parked as a known issue.

---

## Phase 2 — All formats, saving and colour

Goal: every supported format opens and saves correctly, with accurate colour.

- [x] Add `.gif`, `.webp`, `.tiff`, `.tif` and `.svg` (table in 4.1). Animated GIF and WebP play;
      multi-page TIFF pages can be stepped.
- [x] SVG via `resvg`/`usvg`, sharp at every zoom, scripts and external resources blocked.
- [x] Save As to `.jpg`, `.png`, `.gif`, `.webp`, `.tiff`, `.tif` (FMT-02); animated files and
      multi-page TIFFs save the current frame or page. JPEG quality and TIFF compression options.
- [x] Keep EXIF, ICC and XMP metadata on save where the format allows (FMT-03).
- [x] Read EXIF orientation (display upright) and date taken; add "date taken" sort.
- [x] Colour management with `lcms2`: embedded ICC profile to display profile (AT-04).
- [x] Pasted clipboard pixels open as an unsaved image; saving defaults to `.png` (FMT-04).
- [x] Unit test: one decode/encode round trip per supported extension.

**Maintainer checks**
- Open one file of each type, including an animated GIF, an animated WebP, a multi-page TIFF and
  an SVG.
- Save a JPEG as PNG and TIFF; check the date taken survives (view in Windows file properties).
- AT-04 with a photo exported in Adobe RGB.

**Log**
- 2026-11-25: The maintainer's decisions before starting:
  - **Save options:** after the system Save dialog, a small RGView box shows only the options
    for the chosen type: JPEG quality (default 90); WebP lossy (quality 90) or lossless; TIFF
    LZW, ZIP or no compression. Enter accepts, Esc cancels. PNG and GIF have no box. The last
    choices are remembered in `rgview.json`.
  - **Colour management:** View → Colour Management, on by default and saved. On Windows,
    images are converted to the profile of the monitor the window is on; macOS and Linux
    convert to sRGB until they can be tested.
  - **Frames and pages:** new commands `ViewNextFrame` (Page Down), `ViewPreviousFrame`
    (Page Up) and `ToggleAnimation` (Space), also in the Go menu.
  - **Overwrite on save:** the system Save dialog's "Replace this file?" question is the
    confirmation for Save As; the dispatcher still confirms any overwrite that does not go
    through a system dialog. ARCH-02 in SPEC.md updated.
- 2026-11-25: Phase 2 built. 149 unit tests, clippy, fmt and `cargo deny` pass. New
  dependencies: `tiff`, `resvg` (same version as Slint's), `kamadak-exif`, `lcms2` (Little CMS),
  `webp` (libwebp), `crc32fast`; `raw-window-handle` in the app; the GIF and WebP features of
  `image`. All GPLv3-compatible.
- 2026-11-25: How it works:
  - Saving reads the file again rather than using the screen copy, so 16-bit PNG and TIFF stay
    16-bit, pixels keep their stored orientation with the EXIF orientation tag, and the file's own
    colour profile is kept. The new file is written under a temporary name and then renamed, so
    a failed save never damages an existing file. Transparency is laid over white for JPEG.
  - Metadata kept: ICC, EXIF and XMP in JPEG, PNG, WebP and TIFF (EXIF in TIFF as proper EXIF
    and GPS directories, so Windows shows the date taken). GIF holds none.
  - Animated GIF/WebP: all frames decoded up front (at most 1 GB; beyond that only the first
    frames play and a notice says so). Delays of 10 ms or less play at 100 ms, like browsers.
    Stepping a frame pauses the animation; frames wrap round, pages stop at the first and last.
  - SVG: drawn at its own size for the normal view; zoomed in past 100% the visible part is drawn
    again from the vector data, so lines and text stay sharp. External files and web images are
    never loaded.
  - Date taken: read only when sorting by it. Files without one (screenshots, drawings) go after
    the photos in both orders.
  - Colour management: images converted on the decoder threads (relative colorimetric with black
    point compensation). The test PC's display profile is sRGB, so untagged images skip the conversion;
    an Adobe RGB 600 x 400 JPEG took 9 ms. The monitor's profile is checked every 2 s. Turning
    colour management off or on reloads the image on screen and keeps the zoom and position.
  - Pasted pixels are treated as sRGB and saved as pasted, not in display colours.
  - Save As on a name with no extension (macOS and Linux only; Windows adds one) adds the
    suggested extension and, if that file exists, asks before replacing it in the dispatcher.
- 2026-11-25: Checked by driving the debug build on the test PC (OpenGL): animated GIF plays,
  pauses with Space and steps with Page Down; a three-page TIFF with different page sizes steps
  and stops at the last page; SVG sharp at 600% with text; an Adobe RGB JPEG tagged "rotate"
  shows upright; Save As to TIFF through the system dialog and the options box; Windows
  Explorer shows the saved TIFF's date taken; RGView reopens it upright.
- 2026-11-25: Fixed: while the system Open or Save dialog was open, RGView's own window still
  took keys, so Space or the arrow keys ran commands behind the dialog (also true of the Open
  dialog since Phase 1). Commands are now ignored until the dialog closes.
- 2026-11-25: The maintainer's requests: small sample images in `tests/samples` (animated GIF, SVG, Adobe
  RGB JPEG stored sideways, 16-bit PNG, dated JPEG, WebP, a TIFF saved by RGView) used by the
  format tests; the 4 MB three-page TIFF stays out (multi-page is tested with a file built in
  code). CI's unsafe-code check now matches only the `#[allow(unsafe_code)]` and
  `#![allow(unsafe_code)]` attributes, and a new CI check fails on any file with a UTF-8
  byte-order mark. CLAUDE.md: source files are written only with the file tools.
- 2026-11-25: Fixed (found by the sample tests): a photo stored sideways with an EXIF orientation
  tag came out sideways when saved as GIF, which cannot hold EXIF (also JPEG with an EXIF block
  over 64 KB). The pixels are now turned upright when the tag cannot go with them.
- 2026-11-25: The maintainer checked the release build: no black strip under the menu bar on the GPU,
  OpenGL or Software renderer; the strip in Claude's screenshots came from the screen capture.
- 2026-11-25: Not checked by Claude (needs a person): colour management on/off on a real Adobe RGB
  photo (AT-04), animated WebP (no sample file), date-taken sort on a real shoot, JPEG and WebP
  save options, pasting pixels and saving them, the GPU and Software renderers.
- 2026-11-25: The maintainer approved Phase 2.

---

## Phase 3 — Tools and everyday actions

Goal: the built-in tools and the actions a home user reaches for.

- [x] Rotate 90° left/right, flip horizontal/vertical.
- [x] Crop tool with presets free, 1:1, 3:2, 4:3, 16:9; crop, copy or save.
- [x] Resize tool: pixels or %, lock proportions, resampling method, size preview.
- [x] Colour picker: HEX, RGB, HSL; click to copy.
- [x] Frame navigation tool: pause/resume, step, save one frame, export all.
- [x] Checkerboard behind transparency (`None`, `Client`, `Image`) and background colour.
- [x] Copy image, copy path.
- [x] Delete to recycle bin with confirmation, handled in the command bus (ARCH-02, AT-08).
- [x] Full screen and slideshow (1–60 s interval, countdown option, loops) (AT-03).

**Maintainer checks**
- Crop a photo to 3:2 and save; resize to 50% and save.
- AT-03 and AT-08.

**Log**
- 2026-11-25: The maintainer's decisions before starting:
  - **Edits:** rotate, flip, crop and resize change the picture on screen as unsaved changes;
    the title shows "(edited)" and Save As saves the edited picture with its metadata. Moving to
    another image, opening another, starting a slideshow or closing asks "Discard your
    changes?", confirmed in the dispatcher. No plain Save command.
  - **Tools** (Crop, Resize, Colour Picker, Frames) open one at a time in a panel at the right of
    the image area; Esc or the panel's Close button closes it.
  - **Slideshow and background:** View → Slideshow Options… (interval 1–60 s, countdown on or
    off) and View → Background (Theme, Black, Grey, White), saved in `rgview.json`; Phase 5
    moves them into Settings.
  - **Checkerboard:** behind the image by default.
- 2026-11-26: Phase 3 built. 162 unit tests, clippy, fmt and `cargo deny` pass. New
  dependency: `trash` (MIT) for the recycle bin.
- 2026-11-26: How it works:
  - Edits run on a worker thread on every frame of the picture on screen; Save As, Copy and
    Export apply them again to the file's own full-quality pixels, turned upright first (the
    EXIF orientation tag is reset to match). After Save As the changes count as saved; saving
    over the file on screen shows the saved file.
  - Leaving an edited image by a command (next, previous, first, last, Go to, next or previous
    folder, slideshow, Exit) asks in the dispatcher; a gallery click, a dropped or opened file,
    pasted pixels and the window's close button ask through the same question.
  - Crop: drag to select, drag inside to move; aspect presets keep the drag's landscape or
    portrait shape. "Save Selection As…" saves just the selection as a new file (name ends
    "cropped") and leaves the picture on screen as it is.
  - Resize: pixels or percent, "Keep proportions" fills in the other field, four resampling
    methods (Lanczos default), the new size and megapixels shown before resizing.
  - Colour Picker: reads the pixel under the pointer; a click keeps it. Alpha is shown only for
    transparent pixels. (Changed below: values are now the file's own.)
  - Frames: previous, play or pause, next, Save This Frame As…, Export All Frames… (PNG files
    named "<name> frame 001.png" or "page", a number added rather than replacing a file).
  - Full screen hides the menu bar, toolbar, gallery and status bar; the viewing keys (arrows,
    Home, End, Page Up and Down, Space, F5, F11, Delete) and Esc still work there.
  - Slideshow: full screen, 5 s per image by default, loops; Esc or F5 stops it and returns to
    the window as it was. An image edited during a slideshow is not moved past.
  - Delete moves the file to the recycle bin, then shows the next image (the previous one if it
    was the last).
- 2026-11-26: Checked by driving the debug build on the test PC (OpenGL): rotate shows "(edited)";
  Next asks "Discard changes", Esc keeps them; Crop panel, selection and Crop (233 × 250);
  Save As PNG of the edited picture is 233 × 250 and Next then moves without asking;
  checkerboard behind a transparent PNG; Colour Picker values; full screen and Esc; slideshow
  advancing every 5.00 s and stopping with Esc; Delete with confirmation to the recycle bin.
- 2026-11-26: Fixed while checking: with the menu bar hidden in full screen, its shortcuts
  stopped working (arrows, F11); the window now takes those keys itself in full screen.
- 2026-11-26: Not checked by Claude (needs a person): Resize, Copy Image, Copy Selection and the
  colour Copy buttons (clipboard contents), Export All Frames, Slideshow Options and the
  countdown, Background colours, the GPU and Software renderers.
- 2026-11-26: Committed as "Phase 3 (awaiting approval)". Changes the maintainer asked for afterwards:
  - Colour Picker shows the image file's own values (HEX, RGB, HSL), and Copy copies them. While
    the picker is open, the file is read again on a worker thread (upright, with the edits, every
    frame) and kept only until the picker closes. When colour management shows the pixel
    differently, an "On screen:" line under each value gives the displayed value; the swatch
    shows the colour as on screen.
  - Release profile: `codegen-units = 1` removed (thin LTO kept), because the release build ran
    the PC out of memory; full LTO is now a Phase 7 item for the 1.0 build.
- 2026-11-26: Colour management confirmed on by default for a new user (spec 4.3, with a test).
- 2026-11-26: The maintainer approved Phase 3.

---

## Phase 4 — Advanced viewing features

Goal: the three features that set RGView apart.

- [x] Free panning on by default, with the Settings toggle (section 5.1, PRO-PAN-01 to 07, AT-02).
- [x] File Watcher with `notify` and `notify-debouncer-full`: create, change, delete, rename;
      300 ms debounce; wait until the file is readable; polling fallback on network drives;
      batched updates (section 5.2, PRO-FW-01 to 06, AT-05, AT-06).
- [x] Optional "Jump to newest file" (PRO-FW-05).
- [x] Mouse click actions for six buttons with the default bindings in 5.3; 4 px drag threshold;
      double-click delay; Delete confirmation; Restore defaults (PRO-MOUSE-01 to 05, AT-07).
- [x] Open in editor (`IG_OpenEditingApp`) using the editor chosen in Settings.

**Maintainer checks**
- Zoom to 400% on a corner and drag it to the centre.
- Keep RGView open on a folder while exporting from a photo editor: new files appear on their own.
- Cull a folder with the mouse Back/Forward buttons.

**Log**

- 2026-11-26: The maintainer's decisions before building:
  - **Options before the Settings window:** menu items now (View → Free Panning; Tools → Watch
    Folder for Changes, Jump to Newest File); Phase 5 adds them to Settings as well.
  - **Editor:** the first Open in Editor asks for the editor program with an Open dialog and
    remembers it; Tools → Choose Editor… changes it.
  - **Right-click menu:** a short one with commands RGView already has: Open in Editor, Copy
    Image, Copy Path, Rotate Left, Rotate Right, Save As…, Delete.
  - **Wheel click (`SetZoomForMouseClick`):** when fitted, zoom to 100% keeping the clicked
    point under the pointer; otherwise back to Fit to window.
  - **Mouse bindings:** Tools → Mouse Buttons… opens a small box with the six buttons, a
    drop-down each and Restore defaults; Phase 5 moves it into Settings → Mouse unchanged.
  - **Key names (spec 9.3):** `EnableFileWatcher`, `MouseClickActions`, `EnableFreePan`,
    `JumpToNewestFile`, `ConfirmMouseDelete`, `EditorPath`.
- 2026-11-26: Phase 4 built. 182 unit tests, clippy, fmt and `cargo deny` pass. New
  dependencies: `notify` (CC0-1.0) and `notify-debouncer-full` (MIT or Apache-2.0).
- 2026-11-26: How it works:
  - Free panning: the image can be dragged until its nearest edge reaches the centre of the
    image area, at any zoom and for small images too; with it off, panning is clamped as before.
    `PanToLeft/Right/Top/Bottom` commands exist for bindings (PRO-PAN-06); they have no keys yet
    (custom shortcuts come in Phase 5).
  - File Watcher: watches the open folder only (not subfolders, not a list of files from the
    command line). New and changed files are passed on once they open for reading and their
    size has stopped changing; changes arrive in batches at most every 250 ms. On a network
    drive, or if the native watcher fails, the folder is checked every 2 s and the status bar
    says "checking for changes every 2 s". A changed file on screen reloads keeping zoom and
    pan; a deleted one is replaced by the next image (the previous if it was the last).
  - Jump to Newest File shows a new file as it arrives, unless the image on screen has unsaved
    edits. A file arriving in an empty folder is shown either way.
  - Mouse: clicks count only under 4 px of movement; with a double-click binding, a left click
    waits for the Windows double-click time. Bindings act on the image area; with Crop or the
    Colour Picker open, the left button belongs to the tool. The Mouse Buttons box lists the
    commands by their command names (spec 4.4) and holds the "Ask before a mouse button deletes
    an image" check box (PRO-MOUSE-04). The keyboard Delete always asks.
  - Open in Editor opens the file on disk; with unsaved edits the status bar says they are not
    in it. Not available for a pasted image until it is saved.
- 2026-11-26: Fixed while checking (both were in the approved Phase 3 build too):
  - Full screen left a strip with "Help" at the top of the screen on Windows: the menu bar was
    removed rather than hidden. It is now hidden, which also keeps its shortcuts working in
    full screen, so the separate full-screen key handling from Phase 3 was removed.
  - No menu item ever showed its tick (Fit to Window, Show Gallery, Colour Management, the sort
    and background choices and so on): Slint needs `checkable` set as well. Fixed for all 24.
- 2026-11-26: Checked by driving the debug build on the test PC (OpenGL), on a copy of the sample
  folder: a file copied in appears in the gallery with the image on screen unchanged; dragging
  a small image stops with its left edge at the centre; deleting the image on screen in another
  program shows the next one; overwriting the image on screen reloads it at the same 150% zoom;
  renaming another file keeps the selection; Jump to Newest File shows a new file at once;
  right-click opens the menu at the pointer; Back and Forward move through the folder;
  double-click toggles full screen with no strip; the arrow keys, Home and Delete (which asks)
  work in full screen; the Mouse Buttons box shows the defaults; Ctrl+E starts the chosen editor
  with the file on screen (Notepad as a stand-in, closed again).
- 2026-11-26: Not checked by Claude (needs a person): choosing the editor the first time, the
  wheel click on a large photo, a binding changed and saved in the Mouse Buttons box, the
  network-drive polling, AT-05's 50 large TIFFs at 2 a second, and the GPU and Software
  renderers.
- 2026-11-26: Committed as "Phase 4 (awaiting approval)". The maintainer asked for AT-05 to be run before
  the maintainer's checks. Release build; a script writes 30.6 MB uncompressed TIFFs (3000 × 3400) into
  the watched folder at 2 a second, each in 1 MB pieces over about 0.3 s like a tethering app,
  with Jump to Newest File on so every file is decoded and shown, while pinging the window
  every 50 ms to time its replies.
  - First run (OpenGL, 50 files): each file appeared once and all 50 were shown with no decode
    errors, but 23 were decoded twice: Windows sends late write events after a file is closed,
    which came through as "changed". Fixed: a write that leaves the file's size and modified
    time as last reported is ignored. New unit test for this pattern.
  - After the fix: OpenGL, 50 files: 50 added, 50 decodes, 50 shown, no warnings or errors;
    window replies median 0.2 ms, longest 28 ms, none over 100 ms. GPU, 20 files: 20 / 20 / 20,
    longest reply 36 ms. Software, 20 files: 20 / 20 / 20, longest reply 11 ms.
  - GPU only: the graphics library logs "leak detected" warnings when the window closes. This
    happens on a plain open and close too, so it is not the watcher; noted as a known item.
- 2026-11-26: Memory after the burst. With 6.6 GB free the budget was 1,645 MB; the cache
  filled to 1,634 MB (32 photos) and then dropped the oldest, so the ~2 GB peak was the budget
  plus about 300 MB for the app and the photo on screen. But it stayed at 2,040 MB a minute
  later: nothing gave memory back. The maintainer's decisions:
  - After 60 s with no navigation, or when the window is minimised, the cache is trimmed to
    the photo on screen and the two either side.
  - Free RAM is checked again at each trim and about once a minute while browsing; the budget
    follows it (25% of free RAM, 256 MB minimum, 2 GB maximum) and shrinks at once if other
    programs need memory. The cache's own memory counts as available, so a full cache does not
    shrink its own budget; changes under 5% are ignored. The 256 MB minimum (in the code since
    Phase 1) is now in the spec. Added as NFR-MEM-01.
- 2026-11-26: Re-run on OpenGL (release build, 6.6 GB free, budget 1,641 MB), RGView's private
  memory:
  - before the burst 38 MB; end of the 50-file burst 1,936 MB;
  - a minute later with no navigation 451 MB (cache trimmed from 1,481 MB to 153 MB, 3 photos);
  - after a second burst of 20 files 1,480 MB; 6 s after minimising 456 MB (trimmed from
    1,174 MB to 153 MB); restored 471 MB.
  - The once-a-minute check lowered the budget to 1,515 MB during the burst (4.4 GB free:
    Windows was caching the 1.5 GB of new files) and dropped 3 photos.
  - All 70 files appeared once, no warnings or errors; longest window reply 24 ms.
  - Unit tests: trimming keeps only the given photos; a smaller budget drops the oldest at
    once but keeps the most recent; the budget follows free RAM within its limits.
  - Minimised is read from Windows directly (`IsIconic`) as well as from Slint, which updates
    its own flag only on some window events.
- 2026-11-26: Idle memory with one 12 MP photo measured (178 MB at Fit, 382 MB at 100%); the
  spec's target is now ≤ 250 MB at Fit and ≤ 400 MB at 100% on OpenGL (the maintainer's decision), with a
  low-priority Phase 7 item to lower it further.
- 2026-11-26: The maintainer approved Phase 4.

---

## Phase 5 — Settings window and polish

Goal: everything adjustable in one tidy Settings window, and the app pleasant to use.

- [x] Settings window pages: General, Viewer, Keyboard, Mouse, Appearance.
- [x] Custom keyboard shortcuts and mouse-wheel actions.
- [x] All UI strings in one resource file, Australian English (NFR-I18N-01).
- [x] Keyboard-only operation and screen-reader names (NFR-A11Y-01).
- [x] Per-monitor DPI, crisp at 100–300%, optional true 1:1 pixels at 100% (NFR-DPI-01).
- [x] Settings → General shows the settings folder with an Open folder button (CFG-06).
- [x] Windows 11: a forced Dark or Light theme also recolours the native title bar and menu bar
      (immersive dark mode), not just Follow System. Title bar done; the menu bar keeps the
      system theme, a known Slint limitation accepted by the maintainer (see the log).

**Maintainer checks**
- Change a shortcut and a mouse binding; restart; both persist.
- Run on the test PC at 100% and 150% display scaling.

**Log**

- 2026-11-26: The maintainer's decisions before building:
  - **Settings form:** a full-window page inside the main window (separate windows are out of
    scope): page list on the left, the page on the right; Close or Esc returns to the photo.
  - **Pages:** General (Watch folder for changes, Jump to newest file, Editor with Choose…,
    settings folder with Open folder); Viewer (new images open at Fit or Actual size, Free
    panning, what 100% shows, pixel-sharp scaling from, Colour management, transparency,
    background, slideshow seconds and countdown); Keyboard (every command and its shortcut,
    click a row and press keys, Clear, Restore defaults); Mouse (the six buttons, ask before
    delete, the wheel actions, Restore defaults); Appearance (theme, Show gallery, renderer on
    restart). The menu items and the Mouse Buttons box stay as well.
  - **Wheel actions:** Wheel, Ctrl+Wheel, Shift+Wheel and Alt+Wheel, each one of Zoom,
    Next/previous image, Pan up/down, Pan left/right or Nothing. Defaults: Wheel zoom,
    Ctrl+Wheel zoom, Shift+Wheel pan left/right, Alt+Wheel next/previous image. Sideways
    scrolling (touchpad or tilt wheel) pans left/right by default.
  - **100% zoom:** true 1:1 pixels by default; the option makes 100% follow Windows scaling.
    The pixel-sharp threshold and the status-bar zoom figure use the same meaning of 100%.
  - **Interpolation:** smooth, switching to pixel-sharp from 200% by default (the Phase 1
    decision); choices 100%, 200%, 400% and Never. No zoom-step or cache-size settings: zoom
    steps are fixed, and the cache follows NFR-MEM-01.
  - **Shortcuts:** one per command, shown in its menu; any command can have one; assigning a
    key already in use asks whether to move it.
  - **Strings (NFR-I18N-01):** every message built in Rust moves into `ui/strings.slint`, so all
    text is marked for translation in the Slint files; one catalogue `translations/rgview.pot`
    is generated from them and kept in the repository. Each message checked for Australian
    English and the terms colour, Recycle Bin and Settings.
- 2026-11-26: Built so far (all tests, clippy and fmt pass; 193 unit tests):
  - Settings page (Tools → Settings…, Ctrl+,) inside the main window. Changes apply and save at
    once; Close or Esc returns. Opening it again while open closes it.
  - Shortcuts: stored as Slint key names (`Control+Shift+S`); `Shortcuts` in `rgview.json`
    holds only the changes. Every menu item shows its command's current shortcut, and the
    toolbar tooltips follow too. While a new shortcut is being pressed the menus ignore keys,
    so Ctrl+O can be assigned without opening the file dialog. Esc, Tab and Enter are kept for
    moving round dialogs and cannot be shortcuts.
  - Wheel: the action follows the modifier held; sideways scrolling has its own; Next/previous
    image by wheel goes through the dispatcher, so unsaved edits are asked about.
  - 100%: one photo pixel per screen pixel by default; the option makes 100% follow the display
    scaling, and the status bar, the 100% command, Fit's "no larger than 100%" and the
    sharp-pixel switch all use the chosen meaning. Moving to a monitor with other scaling
    follows it.
  - Title bar: Windows 11's dark title bar (`DWMWA_USE_IMMERSIVE_DARK_MODE`) is set for a forced
    Dark or Light theme and redrawn. winit's own `set_theme` only recoloured the title text.
  - The native menu bar keeps the system theme: Slint changes its colours only when the Windows
    theme changes and gives RGView no way to set them.
  - Strings: 160 messages moved into `ui/strings.slint`; questions (Delete, Replace, Discard)
    and decoding and saving errors are now kinds in the core and codecs, put into words by the
    app. Technical detail from Windows or a library stays as a value inside the message. File
    names RGView makes ("… frame 001.png", "… cropped") stay in English.
  - Wording changed while moving: "recycle bin" → "Recycle Bin" (3 messages); "RGView can save
    as JPG, …" → "JPEG, …"; "Go to Image" box title → "Go to image" (like the other box
    titles); "Reset settings" button → "Reset Settings" (like the other buttons); the editor
    failure notice now also points to Settings → General; "N images" is now singular for one
    image; toolbar tooltips show the current shortcut in Windows' style; the colour picker's
    Copy buttons are read as "Copy HEX", "Copy RGB" and "Copy HSL".
  - Checked by driving the debug build: every Settings page shows its values; Ctrl+H set for
    Flip:Horizontal appears in the Edit menu and works; pressing F11 for another command asks
    "Move it?" instead of going full screen; Esc closes the question and then Settings; the
    forced Dark theme gives a dark title bar; messages show from the strings file ("Delete
    image / Move this image to the Recycle Bin?", "This is the first image in the folder.").
  - Not done: generating `translations/rgview.pot` needs Slint's `slint-tr-extractor`
    installed (`cargo install slint-tr-extractor --version 1.19.1`); installing it was blocked
    by Claude Code's permission check, so it waits for the maintainer.
- 2026-11-26: The maintainer installed the extractor: `translations/rgview.pot` generated (375 texts, with
  the plural for "{n} image"); `translations/README.md` gives the command to regenerate it.
- 2026-11-26: The maintainer's decisions on the open points:
  - **Menu bar in a forced theme:** accepted as a known Slint limitation. With Dark or Light
    forced, the title bar follows but Windows' menu bar keeps the system theme; Slint only
    recolours it when the Windows theme changes and offers no way for the app to set it.
  - **Keyboard panning:** new commands `PanLeft`, `PanRight`, `PanUp`, `PanDown` (a tenth of
    the window) on Ctrl+arrows; Ctrl+Home and Ctrl+End pan to the left and right edges.
    Previous and Next Folder move to Ctrl+Page Up and Ctrl+Page Down. Crop and the colour
    picker stay with the mouse. Checked in the debug build: each key runs its command.
  - **Black band under the menu bar** in a dark-theme screenshot: The maintainer checks it on screen.
- 2026-11-26: The maintainer ran all eight Phase 5 checks; all pass. The black band under the menu bar
  appears only in screenshots, never on screen: closed as a screen-capture artefact.
- 2026-11-26: The maintainer approved Phase 5.

---

## Phase 6 — Operating-system integration and printing

Goal: RGView fits into the desktop like a native app.

- [x] Windows file associations (`--set-default-viewer`) for the eight extensions (PLAT-03).
- [x] Set as wallpaper; Open With where the OS supports it (PLAT-02).
- [x] Help → Check for updates opens the GitHub releases page (NFR-PRIV-01). The address is a
      Phase 7 item; until then the menu item says so.
- [x] Print one image fit to the page through the system print dialog; Save as PDF with `printpdf`
      (AT-12). Save as PDF on every platform; Print on Windows only in v1 (PLAT-03, the maintainer's
      decision, 2026-11-26; the menu item is hidden on macOS and Linux). macOS and Linux
      printing moved to "After 1.0".
- [x] One window only (spec 4.2), found missing while building associations: a second RGView
      hands its files to the running one.

**Maintainer checks**
- Double-click a JPEG in File Explorer and it opens in RGView.
- AT-12 on the test printer.

**Log**

- 2026-11-26: The maintainer's decisions before building:
  - **File associations:** `--set-default-viewer` and a "Make RGView the default viewer…" button
    on Settings → General register RGView for the eight extensions for the current user only
    (no admin), which also puts it in Explorer's "Open with" list, then open Windows' Default
    apps page at RGView so the user confirms (Windows does not let an app take the default by
    itself). `--unset-default-viewer` removes the registration.
  - **Set as wallpaper:** the file as saved, with Windows' "Fill" placement. With unsaved
    edits or a pasted image, a PNG copy with the edits is saved in the settings folder and
    used instead.
  - **Save as PDF and printing:** an A4 page turned to match the photo (landscape photo,
    landscape page), the photo fitted inside 10 mm margins and centred. Printing starts the
    print dialog with the same orientation and fits the printer's printable area.
  - **Check for Updates:** the repository is not public yet; the address lives in one place
    as a placeholder and the menu item says so until it is filled in (Phase 7 item).
  - **Wallpaper crate:** `wallpaper` 3.2 with no default features (no download code, no network
    libraries); "Unlicense" added to `deny.toml` (GPL-compatible). Its last release is from
    2020 but `cargo deny` shows no advisories for it or its dependencies (`winapi`, `winreg`).
- 2026-11-26: Built (199 unit tests, clippy, fmt and `cargo deny` pass; 393 texts in
  `translations/rgview.pot`). New dependencies: `wallpaper` (Unlicense), `printpdf` (MIT,
  default features off, `jpeg` on; it shares RGView's `image` crate).
  - One window only: the spec (4.2) asks for it but no phase had built it, and file
    associations need it. A second RGView hands its file paths (made absolute) to the running
    one and exits; the running one comes to the front and opens them, asking about unsaved
    edits as usual. Windows: a named pipe per user that refuses remote clients; macOS and
    Linux: a socket in the user's runtime folder. Nothing goes over the network.
  - File associations: `--set-default-viewer` and Settings → General → "Make RGView the Default
    Viewer…" write, for the current user, the `RGView.Image` file type, `OpenWithProgids` for
    the eight extensions (so RGView is in Explorer's "Open with"), `Applications\rgview.exe`
    and the Default apps registration, then open Default apps. `--unset-default-viewer` removes
    all of it. The button is hidden on macOS and Linux.
  - Set as Wallpaper: JPEG and PNG files as saved; other types, unsaved edits and pasted
    pictures go through an upright PNG copy (`wallpaper.png` in the settings folder). Fill.
  - Save as PDF: system Save dialog; portrait or landscape A4 to match the photo, 10 mm
    margins, centred; the photo with its edits, converted from its own profile to sRGB,
    transparency over white, at most 300 dpi at its printed size (Lanczos), stored as JPEG.
  - Printing (Windows): Windows' print dialog starts in the photo's orientation; the photo is
    fitted and centred in the printer's printable area, keeping its shape even with
    non-square printer dots; Cancel shows "Not printed.". Commands wait while the dialog is
    open, as for the Open and Save dialogs.
- 2026-11-26: Checked by driving the debug build: a second RGView started with one file made
  the first switch to that file and exited (one process left); Save as PDF wrote a portrait A4
  PDF (595 × 842 pt) with the 400 × 600 photo, JPEG-compressed, 184.7 × 277 mm on the margins;
  the print dialog opened on the test printer (a USB laser printer) in Portrait for a portrait photo and
  Landscape for a landscape one, and Cancel showed "Not printed."; `--set-default-viewer` wrote
  every registry entry and opened Default apps with RGView in the list, and
  `--unset-default-viewer` removed them all.
- 2026-11-26: Fixed while checking: opening `ms-settings:defaultapps?…` through `explorer.exe`
  opened the Documents folder; addresses now open with ShellExecute.
- 2026-11-26: Not checked by Claude: printing a page (AT-12 on the test printer); Set as
  Wallpaper (Claude did not change the maintainer's desktop); double-clicking a photo in Explorer with
  RGView as the default; the PDF's look in a PDF reader. Windows opens Default apps at the
  list, not at RGView's own page, and RGView has no icon there yet (the executable has no
  icon; Phase 7 packaging).
- 2026-11-26: Committed as "Phase 6 (awaiting approval)". PLAT-03 now makes Print Windows-only
  in v1 (Save as PDF everywhere); macOS and Linux printing moved to "After 1.0". The
  `wallpaper` crate is kept.
- 2026-11-26: The maintainer ran the five Phase 6 checks (double-click with RGView as the default, AT-12
  print and PDF, wallpaper including a portrait phone photo, Open with, Check for Updates);
  all pass. The maintainer approved Phase 6.

---

## Phase 7 — Release 1.0

Goal: installable builds on GitHub.

- [x] `cargo-packager`: Windows per-user NSIS installer and portable ZIP, macOS DMG; Linux tar.gz
      script (RUST-07, OSS-08). Windows x64 only: native ARM64 comes after 1.0; CI keeps
      compiling it, and the release notes tell ARM PC owners to use the x64 version (the maintainer's
      decision, 2026-11-29).
- [x] Version information in `rgview.exe` (Explorer → Properties → Details): product name
      RGView, file and product version 1.0.0, description "RGView image viewer", copyright
      line; with the icon, through the `winresource` build dependency (MIT, Windows only;
      the maintainer approved, 2026-11-29).
- [x] Build the 1.0 release with full LTO (`lto = "fat"`, `codegen-units = 1`). Until then the
      release profile uses thin LTO with the default codegen units, because full LTO ran the test PC
      out of memory (2026-11-26). The maintainer's decision (2026-11-26): try it once with `--jobs 1`, only
      when the maintainer says the PC is free; if it fails, ship 1.0 with thin LTO. The trial passed
      (2026-11-30), so the release workflow builds with a `dist` profile (full LTO) and local
      release builds stay thin (the maintainer's decision, 2026-11-30). 1.0.0 was built this way.
- [x] Application icon into the executable, the installers and Default apps. The maintainer chose design
      C, "viewfinder" (2026-11-29), from three proposals: `assets/icon/rgview.svg` for 48 px and
      up, with hand-tuned `rgview-16.svg` and `rgview-32.svg` (thicker brackets on whole pixels)
      for the small sizes.
- [x] macOS and Linux builds made in CI; the release notes mark them "untested" (the maintainer's
      decision, 2026-11-26).
- [x] Help → About: version, GPLv3, link to the source, third-party notices (OSS-03, OSS-05).
      The maintainer checked the Third-party Notices page on screen, including scrolling, during
      the Windows Sandbox test (2026-11-30).
- [x] Move the active renderer from the status bar to Help → About and the `--log` output.
- [x] `README.md`, `CHANGELOG.md`, `LICENSE` (section 6.2).
- [x] Fill in the GitHub repository address for Help → Check for Updates once the repository is
      created (the maintainer's decision, 2026-11-26; until then the menu item says it is not available).
- [x] GitHub release with SHA-256 checksums (OSS-07).
- [x] Install tests as a standard user on a clean machine (Windows Sandbox, the maintainer's decision,
      2026-11-26); performance check against the NFR table. The maintainer ran the Sandbox test
      before publishing 1.0.0. Performance: no separate pass for 1.0 (the maintainer's decision,
      2026-11-30); the measurements in the Phase 1, 4 and 7 logs (start-up, preloading, memory)
      meet the NFR targets.
- [x] Release checklist AT-10 and AT-11 (checked against the `v1.0.0` tag, commit 3ebebae).
      AT-11: CI on that commit passed `cargo deny`, the third-party notices check and the SPDX
      check (every `.rs`, `.slint`, `.ps1`, `.sh` and `.yml` file has a header). AT-10: the
      published packages were built by the public release workflow from that commit; our crates
      have no Cargo features, so every build has the same feature set; the UI text has no licence
      prompt, badge or upsell (the only "licence" text introduces the third-party notices).
- Moved to After 1.0: the low-priority idle-memory item (the 1.0 targets are already met).

**Maintainer checks**
- Install from the release on a second PC (or a fresh Windows user account) and run through a
  normal browsing session.

**Log**

- 2026-11-29: Repository created, private, at https://github.com/Rghezzi69/RGView (the
  maintainer's decision); only `main` pushed. Commits use the maintainer's GitHub noreply
  address.
- 2026-11-29: The first CI run (the first time anything was built on macOS and Linux) found
  two problems. (1) The byte-order-mark check failed on GitHub although no file has one: the
  script's last test "failed" under GitHub's stop-on-error shell; the SPDX check had the same
  flaw. Both fixed; the SPDX check now covers `tools` and `assets` too. (2) Four File Watcher
  tests saw no events on macOS: macOS reports changes under the folder's real path
  (`/private/var/…` for `/var/…`), which RGView took for another folder. Paths are now mapped
  back to the folder as opened (unit test added); to be confirmed by the next CI run.
- 2026-11-29: Built: version 1.0.0; the icon and version details in `rgview.exe`
  (`winresource`); the icon on the window and taskbar button (loaded from the exe at the
  monitor's scaling, so 100% uses the hand-tuned 16 and 32 px; Slint's `icon` on macOS and
  Linux); `tools/make-icons` renders `assets/icon/rgview.ico` and the PNGs from the SVGs.
  Help → About: icon, version, licence, source link, renderer (removed from the status bar;
  it was already in the `--log` output), Third-party Notices. Check for Updates opens the
  releases page. `LICENSE` (the GPLv3 text from gnu.org, checksum verified), `README.md`,
  `CHANGELOG.md`. Packaging config for cargo-packager (per-user NSIS, DMG), `tools/package.sh`
  (ZIP, tar.gz), and `.github/workflows/release.yml` (a `v*` tag builds every package, writes
  `SHA256SUMS.txt` and makes a draft release with "untested" notes for macOS and Linux and
  "use x64" for ARM PCs). CI now checks the third-party notices are current.
- 2026-11-29: Windows installer built on the test PC: `rgview_1.0.0_x64-setup.exe`, 12.7 MB
  (target ≤ 30 MB); runs as a normal user (per-user mode, `RequestExecutionLevel user`) with
  the GPL on its licence page. Portable ZIP 15.5 MB. Not yet installed anywhere (Windows
  Sandbox is the maintainer's check).
- 2026-11-29: Bug found and fixed: `--set-default-viewer` and `--unset-default-viewer` exit
  without drawing a frame but left the launch state saying a renderer was starting, so the
  next launch took it for a crash and dropped from OpenGL to Software permanently. This had
  happened on the test PC after the Phase 6 checks. Those paths now record a clean exit; the maintainer's
  `launch-state.json` was reset, and the release build starts on OpenGL again. Not re-run
  with the flags, to leave the maintainer's default-viewer registration alone.
- 2026-11-29: Second CI run: the path fix works (macOS changes now arrive), and the source
  checks pass. Three more problems, all fixed: (1) on macOS a rename showed as a new file with
  the old one left in the list, because the debouncer matches a rename's halves by file ID
  under the path it watches; the folder is now watched under its real path on macOS. (2) On
  macOS a file being written in pieces was shown half-written after a pause in the writing:
  unlike Windows, macOS and Linux let a file be opened while it is written. A file must now
  also be unwritten for 0.25 s before it is shown. (3) On Linux, a preload ran while
  background work was paused, when a worker was already waiting before the pause began; such
  jobs are now held until the pause ends.
- 2026-11-29: Third CI run: Linux and the half-written-file test on macOS pass; the macOS
  rename test still lost the old name (the debouncer never passed it on). The watcher no
  longer relies on it: after a rename without its other half (and, on macOS, after a new
  file), listed files that no longer exist are reported as removed, at most once a second.
  Fifth CI run: every build and test passes on Windows x64, Windows ARM64 (build), macOS
  and Linux; only the third-party notices check fails, as expected until they are generated.
- 2026-11-29: Third-party notices generated with `cargo about` 0.9.3 (the maintainer installed it; this
  version needs `--features cli`, now in the README, `about.toml` and CI): 525 libraries under
  12 licences, 438 KB. libwebp's own BSD licence (Google) is added through a checksummed
  `clarify` entry, since the crate states only its wrapper's MIT licence; Little CMS's own MIT
  notice was already picked up. Some licence files have CRLF line endings, so the file is
  stored byte for byte (`.gitattributes`) and the About box strips them. A fresh generation
  matches the committed file exactly. Not yet looked at on screen: The maintainer was using the PC.
- 2026-11-29: The maintainer's decisions: (1) CI runs macOS only for release tags or when started by
  hand (macOS minutes count ten times on a private repository); ordinary pushes run Windows
  and Linux. Done: macOS is now its own CI job. (2) The release workflow may be run once by
  hand to test the DMG and tar.gz. (3) Uninstalling removes the default-viewer registration
  and keeps the settings: the installer's uninstaller runs `rgview.exe --unset-default-viewer`
  before removing the program. (4) The copyright line stays "the RGView authors".
- 2026-11-29: CI after the change: Windows and Linux pass, macOS skipped as intended. The
  release workflow, run once by hand, built the Windows installer and ZIP (28 MB together) and
  the Linux tar.gz (19.9 MB); the macOS DMG failed with "No matching IconType" because the Mac
  icon format takes only 16, 32, 64, 128, 256, 512 and 1024 px and it was given 24 and 48 px as
  well. The packager now gets only those sizes. The DMG has still never been built.
- 2026-11-29: Second release run (approved by the maintainer): Windows and Linux built again; the DMG failed
  with the same error. Cause: the Mac icon format has no 1024 px standard image (only 512 px at
  Retina density, which cargo-packager recognises by an `@2x` name); 24 and 48 px were never the
  problem (cargo-packager shrinks them to 16 and 32). `tools/make-icons` now also writes
  `rgview-512@2x.png` and the Mac icon list uses it. Checked offline with a copy of
  cargo-packager 0.11.8's icon code and the same `tauri-icns` library: both earlier lists stop
  with "No matching IconType" exactly as on CI; the new list builds a complete .icns (seven
  images, 16 px to 512@2x). No further macOS runs until the maintainer decides (public repository or the
  monthly minutes reset).
- 2026-11-30: Full-LTO trial (`lto = "fat"`, `codegen-units = 1`, `--jobs 1`, set for this
  build only through environment variables, in `target/fat-lto`): succeeded. A first attempt
  stopped when the Claude Code session ended, after compiling some libraries; the restarted
  build took 14 min 44 s, reusing them. Peak memory 2.52 GB for the build (2.40 GB in one
  `rustc`, the final link), lowest free RAM 4.45 GB. `rgview.exe` 35.4 MB (thin LTO
  40.3 MB); it starts on OpenGL and drew its first frame in 1.4 s. `Cargo.toml` is unchanged.
- 2026-11-30: `[profile.dist]` (inherits release; `lto = "fat"`, `codegen-units = 1`) added.
  The release workflow builds with `cargo build --profile dist` and packages with
  `cargo packager --profile dist` and `tools/package.sh zip|tar dist`; the packager config no
  longer builds by itself (`before-packaging-command` removed), so packaging always uses the build
  just made. Everyday `cargo build --release` stays thin LTO.
- 2026-11-30: Before the repository goes public: personal details removed (the maintainer's
  name, local paths, the test PC's and printer's models). `docs/slint-issue.md` became the
  known-issue note `docs/known-issues/gpu-frame-pacing.md`. The history was replaced by a single
  first commit and the GitHub repository created again, so earlier commits and CI runs are not
  published.
- 2026-11-30: Repository public. Actions moved off Node.js 20: `actions/checkout@v7`,
  `actions/upload-artifact@v7`, `actions/download-artifact@v8` (`Swatinem/rust-cache@v2` already
  runs on Node.js 24). A release run started by hand now also makes the draft release, for the
  version in `Cargo.toml`; GitHub creates the tag only when the draft is published.
- 2026-11-30: Release run by hand (all jobs passed): every package built with the `dist`
  profile (full LTO), and the DMG built for the first time. Draft release "RGView 1.0.0" for
  commit 3ebebae, not published: `rgview_1.0.0_x64-setup.exe` 12,194,258 bytes,
  `rgview_1.0.0_windows_x64.zip` 14,642,821, `RGView_1.0.0_aarch64.dmg` 13,285,396,
  `rgview_1.0.0_linux_x64.tar.gz` 17,507,213, `SHA256SUMS.txt` 375. Waiting on: the Windows
  Sandbox install test; then the maintainer publishes the draft.
- 2026-11-30: The maintainer ran the Windows Sandbox test and published RGView 1.0.0; GitHub
  created the `v1.0.0` tag on commit 3ebebae. AT-10 and AT-11 checked against the tag. Phase 7
  complete; the low-priority idle-memory item moved to After 1.0.
- 2026-11-30: The maintainer confirmed the Third-party Notices page looked right during the
  Sandbox test, and decided no separate performance pass is needed for 1.0.

---

## After 1.0

Not part of the 1.0 release; picked up once it is out.

- [ ] Print on macOS and Linux through each system's print dialog (PLAT-03; in v1 Print is
      Windows-only and the menu item is hidden there; Save as PDF already works everywhere).
      The maintainer's decision, 2026-11-26.
- [ ] Native Windows ARM64 installer and ZIP (spec 3.1). In 1.0, ARM PCs run the x64 build
      through emulation; CI already compiles ARM64. The maintainer's decision, 2026-11-29.
- [ ] Low priority: idle memory with one 12 MP photo (moved from Phase 7). The targets
      (≤ 250 MB at Fit, ≤ 400 MB at 100%, OpenGL, after the trim; the maintainer's decision,
      2026-11-26) are already met; this is only a chance to lower it further. Measured
      2026-11-26 (release build, the test PC, window maximised, after the 60 s cache trim):
      empty folder 51 MB; Fit 178 MB; 100% 382 MB; Software renderer at Fit 99 MB. The photo is
      held as the decoded pyramid in the cache (60 MB), a copy of each uploaded level for Slint
      (11 MB at Fit, plus 46 MB once 100% has been shown; both levels are kept until the next
      photo), and the OpenGL texture, whose driver memory counts against RGView. Dropping the
      copies (experiment, not kept) saved 19 MB at Fit and 67 MB at 100% (315 MB), but takes the
      picture off the screen: with Slint's safe image API the copy and the texture go together.
      The `unsafe` borrowed-texture route is ruled out (the maintainer, 2026-11-26). Options to
      look at: keep only the level on screen (drop the others when the view changes), or upload
      only the visible part at 100%.
