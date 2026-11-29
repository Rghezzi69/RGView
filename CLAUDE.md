# RGView — instructions for Claude Code

RGView is a free, open-source (GPLv3) image viewer for a home user keen on photography and image
creation. It is written in Rust with the Slint UI toolkit and runs on Windows 10/11, macOS 14+
(Apple Silicon) and Linux (X11).

## Source of truth

- `docs/SPEC.md` is the product and engineering specification. Requirement IDs (for example
  `FMT-02`, `PRO-FW-03`, `AT-05`) come from it.
- `docs/ROADMAP.md` is the build plan. Work one phase at a time, in order, and tick items off as
  they are done.
- Do not add features, file formats, settings or dependencies that the spec does not call for. If
  something seems missing or wrong in the spec, stop and ask the maintainer rather than inventing it.
- Once the maintainer approves a screen or feature, keep it as it is. Later work adds to it
  rather than redesigning it, unless the maintainer asks for a change.

## Deliberately out of scope

HDR tone mapping, plugins, add-on (SDK) apps and external tools, app stores (MSIX, Microsoft Store,
Flathub), theme and language packs, command-line setting overrides, portable mode, settings
export/import, colour-channel views, colour inversion, lossless compression, frameless and
always-on-top windows, multiple windows, lock-screen images, the `.exif` format, and anything aimed
at businesses (policy files, feature locks, MSI deployment). Do not reintroduce these.

## Build and run (Windows PC)

```
cargo build --release -p rgview-app
cargo run --release -p rgview-app -- "C:\path\to\photos"
cargo test --workspace
cargo clippy --workspace -- -D warnings
cargo fmt --all
cargo deny check
```

## Engineering rules

- Workspace crates: `rgview-app` (binary and Slint UI), `rgview-core` (commands, settings, folder
  model, cache), `rgview-codecs`, `rgview-render` (canvas, colour management), `rgview-platform`
  (OS-specific code).
- `#![forbid(unsafe_code)]` everywhere except `rgview-platform`. The one exception is
  `rgview-app`, which uses `#![deny(unsafe_code)]` because Slint's generated UI code needs a local
  allow (approved by the maintainer, 2026-11-25). `#[allow(unsafe_code)]` is never permitted in our own code;
  CI checks for it.
- Never decode, encode or touch the file system on the UI thread; return results with
  `slint::invoke_from_event_loop`.
- Every user action is a `Command` handled by one dispatcher. Menus, hotkeys, toolbar, mouse and
  tools all produce `Command`s. Destructive commands confirm inside the dispatcher.
- Wrap each decode in `catch_unwind` with `image::Limits` set; a bad file shows an error, never a
  crash.
- Renderer fallback is required from day one. On Windows: OpenGL (FemtoVG) first, then GPU, then
  software; on macOS and Linux: GPU first, then OpenGL, then software (RUST-02). On
  the test PC, wgpu has crashed under DirectX 12 and Vulkan in another Rust program while OpenGL
  worked, so test the OpenGL path on every phase.
- C libraries are limited to Little CMS (`lcms2`) and libwebp (lossy WebP saving).
- Keep all dependencies GPLv3-compatible; `cargo deny check` must pass.
- Write and edit source files only with the file tools (Write, Edit), never with PowerShell
  redirection or `Set-Content`/`Out-File`/`Add-Content`. Every text file is UTF-8 without a
  byte-order mark; CI fails on any file that starts with one.

## Writing

- UI text and documentation in Australian English (colour, centre, licence as a noun).
- Keep the UI plain and uncluttered: this is for a home user, not a professional studio.

## End of each phase

1. All roadmap items for the phase ticked; tests, clippy and `cargo deny` pass.
2. Give the maintainer a short list of what to try by hand (the roadmap's **Maintainer
   checks**).
3. Wait for the maintainer to approve before starting the next phase.
