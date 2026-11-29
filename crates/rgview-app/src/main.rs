// SPDX-License-Identifier: GPL-3.0-or-later
//! RGView: a free, open-source image viewer.
//!
//! Startup order: parse the command line, start the log if `--log`, read settings, choose a
//! renderer (RUST-02), open the window, then run the event loop. Settings and launch state
//! are read before the event loop starts; after that every file operation runs on a
//! background thread (RUST-03).

// RUST-04 asks for `forbid(unsafe_code)`, but Slint's generated UI code needs a local
// `allow(unsafe_code)`, which `forbid` does not permit. `deny` still rejects any unsafe code we
// write; CI also checks that our own sources never contain `allow(unsafe_code)`.
#![deny(unsafe_code)]
// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod text;
mod app;
mod keys;
mod mouse;
mod viewer;

use std::cell::{Cell, RefCell};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rgview_core::cli::CommandLine;
use rgview_core::launch::{self, LaunchState, LaunchStateStore, Renderer, RendererPlan};
use rgview_core::logging;
use rgview_core::settings::{LoadOutcome, RendererChoice, SettingsSaver, SettingsStore};
use slint::ComponentHandle;

slint::include_modules!();

/// Set on a restarted process, so a renderer failure restarts the app at most twice.
const RESTART_COUNT_VAR: &str = "RGVIEW_RENDERER_RESTARTS";
/// Longest the window stays hidden after the event loop starts if the folder has not been
/// listed by then. Slint's own set-up takes about 300 ms of this on the test PC.
const SHOW_WINDOW_BACKSTOP: Duration = Duration::from_millis(1000);

/// Marks the first frame as drawn.
type FrameMark = Box<dyn Fn()>;

fn main() -> ExitCode {
    let start = Instant::now();
    let cli = CommandLine::parse(env::args_os().skip(1));
    let dir = settings_dir();

    if cli.log
        && let Err(e) = logging::init(&dir, start)
    {
        eprintln!("could not start the log: {e}");
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        logging::flush();
        default_hook(info);
    }));
    log::info!(
        "RGView {} starting on {} {}",
        env!("CARGO_PKG_VERSION"),
        env::consts::OS,
        env::consts::ARCH
    );
    log::info!("settings folder: {}", dir.display());
    log::info!("command line: {cli:?}");
    for option in &cli.unknown {
        log::warn!("unknown option {option}");
    }
    let associations = if cli.set_default_viewer {
        Some(true)
    } else if cli.unset_default_viewer {
        Some(false)
    } else {
        None
    };
    // One window only (spec 4.2): if RGView is already running, it takes the files. Paths are
    // made absolute first, as the running RGView has its own current folder.
    let paths: Vec<PathBuf> =
        cli.paths.iter().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect();
    if associations.is_none() && rgview_platform::instance::hand_over(&paths) {
        log::info!("handed {} path(s) to the RGView already running", paths.len());
        logging::flush();
        return ExitCode::SUCCESS;
    }

    let code = run(dir, start, paths, associations);
    logging::flush();
    code
}

/// `--set-default-viewer` (`register` true) or `--unset-default-viewer` (PLAT-03; the maintainer's
/// decision, 2026-11-26): registers RGView for the current user and opens Windows' Default
/// apps page so the user can confirm it, or removes the registration. The window is never
/// shown; it only provides the texts Windows displays.
fn set_associations(register: bool) -> ExitCode {
    let result = if register {
        app::register_file_types().and_then(|()| rgview_platform::desktop::open_default_apps())
    } else {
        app::unregister_file_types()
    };
    match result {
        Ok(()) => {
            log::info!("file associations {}", if register { "registered" } else { "removed" });
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::error!("file associations: {e}");
            ExitCode::FAILURE
        }
    }
}

fn settings_dir() -> PathBuf {
    SettingsStore::default_dir().unwrap_or_else(|| env::temp_dir().join("RGView"))
}

fn run(dir: PathBuf, start: Instant, paths: Vec<PathBuf>, associations: Option<bool>) -> ExitCode {
    let store = SettingsStore::new(&dir);
    let outcome = store.load();
    log::info!("settings: {outcome:?}");
    let settings = outcome.settings();

    let launch_store = LaunchStateStore::new(&dir);
    let Some(plan) = select_renderer(&launch_store, settings.renderer) else {
        log::error!("no renderer could be started");
        eprintln!("RGView could not start any renderer (GPU, OpenGL or software).");
        return ExitCode::FAILURE;
    };
    log::info!("renderer: {:?} (fell back from {:?})", plan.renderer, plan.fell_back_from);

    let window = match MainWindow::new() {
        Ok(w) => w,
        Err(e) => return failed_before_first_frame(plan.renderer, &e.to_string()),
    };

    let saver = match &outcome {
        LoadOutcome::Unreadable { .. } => None,
        _ => Some(SettingsSaver::spawn(store.clone())),
    };
    text::install(&window);
    if let Some(register) = associations {
        // No window is shown, so no frame is drawn: say this was a clean exit, or the next
        // launch would take it for a renderer crash and fall back (found in Phase 7: after
        // `--set-default-viewer`, RGView dropped from OpenGL to Software for good).
        let code = set_associations(register);
        if let Err(e) = launch_store.mark_clean_exit() {
            log::warn!("could not save launch state: {e}");
        }
        return code;
    }
    let app = app::App::install(&window, settings, saver, plan.renderer, start);
    accept_dropped_files(&window);
    // Files from later RGViews (a double-click while this one is open) come here.
    rgview_platform::instance::listen(|paths| {
        app::post(move |app| app.handed_over(paths));
    });

    if let Some(from) = plan.fell_back_from {
        app.borrow_mut().notify(text!(
            invoke_renderer_fell_back,
            from.display_name(),
            plan.renderer.display_name()
        ));
    }
    match &outcome {
        LoadOutcome::Recovered { renamed: true, .. } => {
            app.borrow_mut().notify(text!(invoke_settings_recovered));
        }
        LoadOutcome::Recovered { renamed: false, .. } | LoadOutcome::Unreadable { .. } => {
            app.borrow_mut().notify(text!(invoke_settings_unreadable));
        }
        LoadOutcome::NeedsUpgrade { .. } => app.borrow_mut().ask_settings_upgrade(),
        LoadOutcome::Missing | LoadOutcome::Loaded(_) => {}
    }

    let (first_frame, software_mark) = watch_first_frame(&window, launch_store.clone(), start);

    // The window is shown once the first image is ready, so its first frame already has the
    // photo, but no later than 300 ms after RGView knows which image to wait for (the maintainer's
    // decision, 2026-11-25; see `viewer::SHOW_WINDOW_WAIT`).
    let show_error: Rc<RefCell<Option<String>>> = Rc::default();
    {
        let weak = window.as_weak();
        let show_error = show_error.clone();
        app::set_show_window(move || {
            let Some(window) = weak.upgrade() else { return };
            log::info!("showing the window {} ms after start", start.elapsed().as_millis());
            match window.show() {
                Ok(()) => {
                    if let Some(mark) = software_mark {
                        slint::Timer::single_shot(Duration::ZERO, mark);
                    }
                }
                Err(e) => {
                    *show_error.borrow_mut() = Some(e.to_string());
                    let _ = slint::quit_event_loop();
                }
            }
        });
    }
    app::start_startup_polling();
    if paths.is_empty() {
        app::show_window();
    } else {
        // Listing the folder and decoding start now, on worker threads.
        app.borrow_mut().open_paths(paths);
        // The viewer shows the window when the first image is ready, or SHOW_WINDOW_WAIT after
        // the folder list arrives. This backstop covers a folder that is slow to list.
        slint::Timer::single_shot(Duration::ZERO, move || {
            log::debug!("event loop running {} ms after start", start.elapsed().as_millis());
            slint::Timer::single_shot(SHOW_WINDOW_BACKSTOP, || {
                // Timers that came due while Slint was busy setting up all fire together, and the
                // folder list may have just been handled; then the viewer's own wait applies.
                app::with_app(|app| {
                    if !app.ui.viewer.listed {
                        app::show_window();
                    }
                });
            });
        });
    }
    let result = match show_error.borrow_mut().take() {
        Some(e) => Err(slint::PlatformError::Other(e)),
        None => slint::run_event_loop(),
    };
    let result = match show_error.borrow_mut().take() {
        Some(e) => Err(slint::PlatformError::Other(e)),
        None => result,
    };
    let _ = window.hide();
    app::App::uninstall();
    drop(app);

    match result {
        Ok(()) => {
            // The clean-exit marker: a normal close, even before the first frame, is not a
            // renderer failure.
            if let Err(e) = launch_store.mark_clean_exit() {
                log::warn!("could not update launch state: {e}");
            }
            ExitCode::SUCCESS
        }
        Err(e) if !first_frame.get() => failed_before_first_frame(plan.renderer, &e.to_string()),
        Err(e) => {
            log::error!("event loop ended with an error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Files dragged in from the file manager (spec 4.2). Slint 1.19 does not pass these to its
/// DropArea, so they are taken from the winit window events.
fn accept_dropped_files(window: &MainWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
    window.window().on_winit_window_event(|_window, event| {
        if let winit::event::WindowEvent::DroppedFile(path) = event {
            log::info!("file dropped: {}", path.display());
            let path = path.clone();
            app::with_app(move |app| app.open_paths(vec![path]));
        }
        EventResult::Propagate
    });
}

/// Picks a renderer from the setting and the last launch, writes the launch state, and
/// activates it in Slint. If Slint refuses a renderer, the next one down is tried.
fn select_renderer(store: &LaunchStateStore, choice: RendererChoice) -> Option<RendererPlan> {
    let loaded: LaunchState = store.load();
    let (mut plan, mut state) = launch::plan(choice, &loaded);
    loop {
        if let Err(e) = store.save(&state) {
            log::warn!("could not save launch state: {e}");
        }
        let mut selector = slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name(plan.renderer.slint_name().into());
        if plan.renderer == Renderer::Gpu && cfg!(target_os = "windows") {
            // Use Direct3D 12 on Windows. Left to itself wgpu may pick Vulkan, and some
            // Intel Vulkan drivers (seen on the test PC, igvk64.dll 30.0.101.1339) crash the
            // whole process on the first frame.
            selector = selector.require_d3d();
        }
        let result = selector.select();
        match result {
            Ok(()) => return Some(plan),
            Err(e) => {
                log::error!("renderer {:?} could not start: {e}", plan.renderer);
                let first_failure = plan.fell_back_from.unwrap_or(plan.renderer);
                let (next, next_state) = launch::step_down(choice, &state, plan.renderer)?;
                plan =
                    RendererPlan { renderer: next.renderer, fell_back_from: Some(first_failure) };
                state = next_state;
            }
        }
    }
}

/// Clears the launch state's `Pending` once the first frame is drawn, on a background thread.
/// Returns a flag that turns true at that moment and, for the Software renderer, which cannot
/// report drawn frames, a function to call once the window is shown instead.
fn watch_first_frame(
    window: &MainWindow,
    store: LaunchStateStore,
    start: Instant,
) -> (Rc<Cell<bool>>, Option<FrameMark>) {
    let done = Rc::new(Cell::new(false));

    let mark = {
        let done = done.clone();
        move || {
            if done.replace(true) {
                return;
            }
            log::info!("first frame drawn after {} ms", start.elapsed().as_millis());
            // Not while a frame is being drawn: on the next turn of the event loop.
            slint::Timer::single_shot(Duration::ZERO, app::stop_startup_polling);
            let store = store.clone();
            std::thread::spawn(move || {
                if let Err(e) = store.mark_first_frame() {
                    log::warn!("could not update launch state: {e}");
                }
            });
        }
    };

    let notifier_mark = mark.clone();
    let notifier = window.window().set_rendering_notifier(move |state, _api| {
        if let slint::RenderingState::AfterRendering = state {
            notifier_mark();
            viewer::frame_presented();
        }
    });
    // The software renderer has no rendering notifier. It is the last resort, so count the
    // window being shown as its first frame.
    let software_mark: Option<FrameMark> =
        if notifier.is_err() { Some(Box::new(mark)) } else { None };
    (done, software_mark)
}

/// The renderer failed with an error (not a crash) before drawing anything. Restart the app
/// so the next renderer down is used; the launch state still says this renderer is pending.
fn failed_before_first_frame(renderer: Renderer, error: &str) -> ExitCode {
    log::error!("{renderer:?} failed before the first frame: {error}");
    let restarts: u32 = env::var(RESTART_COUNT_VAR).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    // Software is last in every fallback order; at most two steps lead down to it.
    if renderer != Renderer::Software && restarts < 2 {
        match env::current_exe() {
            Ok(exe) => {
                log::info!("restarting with the next renderer");
                let spawned = std::process::Command::new(exe)
                    .args(env::args_os().skip(1))
                    .env(RESTART_COUNT_VAR, (restarts + 1).to_string())
                    .spawn();
                match spawned {
                    Ok(_) => return ExitCode::SUCCESS,
                    Err(e) => log::error!("could not restart: {e}"),
                }
            }
            Err(e) => log::error!("could not find own executable: {e}"),
        }
    }
    eprintln!("RGView could not start the {} renderer: {error}", renderer.display_name());
    ExitCode::FAILURE
}
