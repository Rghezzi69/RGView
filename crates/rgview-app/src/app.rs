// SPDX-License-Identifier: GPL-3.0-or-later
//! UI-thread application state: owns the settings in memory, the command dispatcher and the
//! viewer, and implements the dispatcher's [`Handler`] on top of the Slint window.
//!
//! Worker threads hand results back with [`post`], which runs a closure on the UI thread
//! through `slint::invoke_from_event_loop` (RUST-03), or a timer during start-up.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rgview_codecs::{
    DecodedImage, Edit, FrameKind, Resample, SaveFormat, SaveOptions, TiffCompression,
};
use rgview_core::colour_text;
use rgview_core::command::{
    Background, CheckerboardMode, ColorFormat, Command, Confirmation, Dispatcher, FlipAxis,
    Handler, RotateDirection, SortBy, Source, Tool, ToolAction, ZoomMode,
};
use rgview_core::launch::Renderer;
use rgview_core::loader::{LoadEvent, LoadedImage, Loader};
use rgview_core::settings::{SLIDESHOW_INTERVAL, Settings, SettingsSaver, Theme};
use slint::ComponentHandle;

use crate::viewer::{PointerMode, SaveFrom, Viewer, display_name, unsaved_image};
use crate::{CommandSource, MainWindow, ThemeMode};

#[path = "app_desktop.rs"]
mod desktop;
#[path = "app_input.rs"]
mod input;
#[path = "app_settings.rs"]
mod settings_page;
pub use desktop::{register_file_types, unregister_file_types};

thread_local! {
    static APP: RefCell<Option<Rc<RefCell<App>>>> = const { RefCell::new(None) };
    /// Shows the main window; taken by the first call to [`show_window`].
    static SHOW_WINDOW: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Sets what [`show_window`] does. Called once at start-up, before the event loop runs.
pub fn set_show_window(show: impl FnOnce() + 'static) {
    SHOW_WINDOW.with(|s| *s.borrow_mut() = Some(Box::new(show)));
}

/// Shows the main window if it is not shown yet. At start-up the window waits until the first
/// image is ready, so its first frame has the photo, or until a time limit (see main.rs).
pub fn show_window() {
    if let Some(show) = SHOW_WINDOW.with(|s| s.borrow_mut().take()) {
        show();
    }
}

type Posted = Box<dyn FnOnce(&mut App) + Send>;

/// Closures from [`post`] waiting to run on the UI thread, in the order they were posted.
static INBOX: Mutex<Vec<Posted>> = Mutex::new(Vec::new());

/// How often the inbox is checked until the first frame is drawn.
const STARTUP_POLL: Duration = Duration::from_millis(4);

/// Runs `f` on the UI thread with the app. Safe to call from any thread.
pub fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    INBOX.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(f));
    if slint::invoke_from_event_loop(drain_inbox).is_err() {
        log::debug!("event loop gone; result dropped");
    }
}

/// Runs everything in the inbox, including anything posted meanwhile.
fn drain_inbox() {
    loop {
        let posted = std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()));
        if posted.is_empty() {
            return;
        }
        for f in posted {
            with_app(f);
        }
    }
}

thread_local! {
    static STARTUP_POLLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Slint's winit backend runs `invoke_from_event_loop` closures only after the window's first
/// frame, and before the window is shown it runs single-shot timers but not repeating ones
/// (both seen on the test PC, 2026-11-25). Until the first frame, a chain of single-shot timers
/// empties the inbox, so the first image can be ready before the window is shown.
pub fn start_startup_polling() {
    STARTUP_POLLING.with(|p| p.set(true));
    slint::Timer::single_shot(STARTUP_POLL, poll_once);
}

fn poll_once() {
    if STARTUP_POLLING.with(std::cell::Cell::get) {
        drain_inbox();
        slint::Timer::single_shot(STARTUP_POLL, poll_once);
    }
}

/// Called once the first frame is drawn; from then on `invoke_from_event_loop` does the work,
/// and background decoding (preloads, thumbnails) may start.
pub fn stop_startup_polling() {
    STARTUP_POLLING.with(|p| p.set(false));
    with_app(|app| {
        app.ui.viewer.startup_finished();
        app.ui.start_display_watch();
        app.ui.start_memory_upkeep();
        // The window exists now: give the title bar the chosen theme, and on Windows the icon.
        app.ui.apply_settings();
        if let Some(hwnd) = app.ui.window().as_ref().and_then(native_window) {
            rgview_platform::set_window_icon(hwnd);
        }
    });
    drain_inbox();
}

/// Runs `f` with the app, on the UI thread. If the app is busy (a Slint callback fired while
/// it was being changed), `f` runs on the next turn of the event loop instead.
pub fn with_app(f: impl FnOnce(&mut App) + 'static) {
    let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
    match app.try_borrow_mut() {
        Ok(mut app) => f(&mut app),
        Err(_) => slint::Timer::single_shot(std::time::Duration::ZERO, move || with_app(f)),
    }
}

/// The question currently shown in the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenDialog {
    /// A destructive command waiting in the dispatcher.
    Confirmation,
    /// Older settings format (CFG-05): reset, or quit without changes.
    SettingsUpgrade,
    /// Go to Image: asks for a number.
    GoTo,
    /// Save options for JPEG, WebP or TIFF (FMT-02).
    SaveOptions,
    /// Slideshow interval and countdown.
    SlideshowOptions,
    /// Mouse button bindings (spec 5.3).
    MouseButtons,
    /// Settings → Keyboard: "This key is in use. Move it?"
    MoveShortcut,
    /// Help → About (OSS-05).
    About,
}

/// A Save As in progress: what to save, where, and how.
struct SaveRequest {
    from: SaveFrom,
    target: PathBuf,
    options: SaveOptions,
    /// Saving the whole picture: how many edits the new file holds, so they count as saved.
    /// `None` for a crop selection saved on its own.
    edits_saved: Option<usize>,
}

/// Something that leaves the image on screen but is not a command, waiting for "Discard
/// your changes?" (the maintainer's decision, 2026-11-25).
enum Leave {
    Open(Vec<PathBuf>),
    Gallery(usize),
    Pasted(Arc<DecodedImage>, Arc<LoadedImage>),
    Close,
}

/// A running slideshow (spec 4.2, AT-03).
struct Slideshow {
    /// Ticks once a second, for the countdown.
    _timer: slint::Timer,
    remaining: u8,
    /// Full screen before the slideshow started, to return to.
    was_full_screen: bool,
}

pub struct App {
    dispatcher: Dispatcher,
    pub ui: Ui,
}

/// The parts of the app the dispatcher drives.
pub struct Ui {
    window: slint::Weak<MainWindow>,
    settings: Settings,
    /// `None` when the settings file could not be read, so it must not be overwritten.
    saver: Option<SettingsSaver>,
    dialog: Option<OpenDialog>,
    notices: VecDeque<String>,
    /// Save As waiting for an answer (overwrite or options).
    pending_save: Option<SaveRequest>,
    /// A system Open or Save dialog is open. Windows does not stop RGView's own window taking
    /// keys meanwhile, so commands are ignored until it closes.
    system_dialog_open: bool,
    /// The open tool panel.
    tool: Option<Tool>,
    full_screen: bool,
    slideshow: Option<Slideshow>,
    pending_leave: Option<Leave>,
    /// Resize panel: the unit the fields are in (0 pixels, 1 percent).
    resize_unit: i32,
    /// Mouse clicks, the Mouse Buttons box and Open in Editor (see `app_input.rs`).
    input: input::InputState,
    /// Cache trimming and budget checks.
    memory: MemoryUpkeep,
    /// The Settings page (see `app_settings.rs`).
    settings_page: settings_page::SettingsPageState,
    pub viewer: Viewer,
}

impl App {
    /// Creates the app, wires the window's callbacks to it and makes it reachable from
    /// [`post`].
    pub fn install(
        window: &MainWindow,
        settings: Settings,
        saver: Option<SettingsSaver>,
        renderer: Renderer,
        start: Instant,
    ) -> Rc<RefCell<App>> {
        window.set_renderer_name(renderer.display_name().into());
        window.set_status_text(text!(invoke_no_image_open).into());

        let loader = Arc::new(Loader::new(
            rgview_core::loader::default_cache_budget(),
            Arc::new(|event: LoadEvent| post(move |app| app.ui.viewer.on_load_event(event))),
            settings.colour_management,
        ));
        // Until the first frame is drawn, decode only the image to show (see `startup_finished`).
        loader.pause_background(true);
        let mut viewer = Viewer::new(window, loader, renderer != Renderer::Software, start);
        viewer.zoom_mode = settings.zoom_mode;
        viewer.sort_by = settings.sort_by;
        viewer.sort_order = settings.sort_order;
        viewer.set_free_pan(settings.enable_free_pan);
        viewer.set_jump_to_newest(settings.jump_to_newest_file);
        viewer.set_watching(settings.enable_file_watcher);
        viewer.set_zoom_meaning(
            settings.actual_size_follows_scaling,
            settings.pixel_sharp_from.zoom(),
        );
        crate::keys::install(&rgview_core::shortcuts::effective(&settings.shortcuts));

        let app = Rc::new(RefCell::new(App {
            dispatcher: Dispatcher::new(),
            ui: Ui {
                window: window.as_weak(),
                settings,
                saver,
                dialog: None,
                notices: VecDeque::new(),
                pending_save: None,
                system_dialog_open: false,
                tool: None,
                full_screen: false,
                slideshow: None,
                pending_leave: None,
                resize_unit: 0,
                input: input::InputState::default(),
                memory: MemoryUpkeep::default(),
                settings_page: settings_page::SettingsPageState::default(),
                viewer,
            },
        }));
        {
            let mut app = app.borrow_mut();
            let mode = app.ui.settings.checkerboard_mode;
            app.ui.viewer.set_checkerboard(mode);
        }
        app.borrow().ui.apply_settings();
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));

        window.on_command(|name, source| {
            with_app(move |app| app.command_by_name(&name, source));
        });
        window.on_dialog_answered(|confirmed| with_app(move |app| app.dialog_answered(confirmed)));
        window.on_save_options_answered(|confirmed| {
            with_app(move |app| app.save_options_answered(confirmed));
        });
        window.on_notice_closed(|| with_app(|app| app.ui.next_notice()));
        window.on_canvas_resized(|w, h| with_app(move |app| app.ui.viewer.canvas_resized(w, h)));
        window.on_canvas_pressed(|x, y| with_app(move |app| app.ui.viewer.pointer_pressed(x, y)));
        window.on_canvas_dragged(|x, y| with_app(move |app| app.canvas_dragged(x, y)));
        window.on_canvas_released(|| with_app(|app| app.ui.viewer.pointer_released()));
        window.on_canvas_button(|button, down, x, y| {
            with_app(move |app| app.canvas_button(button, down, x, y));
        });
        window.on_mouse_buttons_answered(|confirmed| {
            with_app(move |app| app.mouse_buttons_answered(confirmed));
        });
        window.on_mouse_buttons_restore(|| with_app(|app| app.mouse_buttons_restore()));
        window.on_about_closed(|| with_app(|app| app.ui.close_about()));
        window.on_open_source(|| with_app(|app| app.ui.open_source_page()));
        window.on_shortcut_for(|command, _version| crate::keys::for_menu(&command));
        window.on_shortcut_text(|command, _version| crate::keys::text_for(&command));
        window.on_settings_changed(|what| with_app(move |app| app.ui.settings_changed(&what)));
        window.on_settings_action(|name| with_app(move |app| app.ui.settings_action(&name)));
        window.on_shortcut_captured(|text, control, shift, alt, meta| {
            with_app(move |app| app.ui.shortcut_captured(&text, (control, shift, alt, meta)));
        });
        window.on_key_pressed(|text, control, shift, alt, meta| {
            let Some(pressed) = crate::keys::from_press(&text, control, alt, shift, meta) else {
                return false;
            };
            let Some(command) = crate::keys::command_for(&pressed) else { return false };
            with_app(move |app| app.dispatch(command, Source::Hotkey));
            true
        });
        window.on_canvas_wheel(|x, y, dx, dy, control, shift, alt| {
            with_app(move |app| app.canvas_wheel(x, y, dx, dy, (control, shift, alt)));
        });
        window.on_gallery_clicked(|i| {
            with_app(move |app| app.gallery_clicked(usize::try_from(i).unwrap_or(0)));
        });
        window.on_canvas_hover(|x, y| with_app(move |app| app.ui.viewer.pointer_hover(x, y)));
        window.on_slideshow_options_answered(|confirmed| {
            with_app(move |app| app.slideshow_options_answered(confirmed));
        });
        window.on_escape_pressed(|| with_app(|app| app.escape_pressed()));
        window.on_crop_aspect_changed(|| with_app(|app| app.ui.crop_aspect_changed()));
        window.on_resize_edited(|which| with_app(move |app| app.ui.resize_edited(which)));
        // Closing the window with unsaved edits asks first (the maintainer's decision, 2026-11-25).
        window.window().on_close_requested(|| {
            let keep = APP
                .with(|a| a.borrow().clone())
                .and_then(|app| app.try_borrow_mut().ok().map(|mut app| app.close_requested()))
                .unwrap_or(false);
            if keep {
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
        window.on_gallery_scrolled(|offset, width| {
            with_app(move |app| app.ui.viewer.gallery_scrolled(offset, width));
        });
        app
    }

    /// Removes the app from the UI thread's reach, before the window closes.
    pub fn uninstall() {
        APP.with(|a| a.borrow_mut().take());
    }

    /// Queues a one-off notice for the strip under the toolbar.
    pub fn notify(&mut self, text: String) {
        self.ui.notices.push_back(text);
        if self.ui.notices.len() == 1 {
            self.ui.show_notice();
        }
    }

    /// Asks whether to reset settings saved in an older format (CFG-05).
    pub fn ask_settings_upgrade(&mut self) {
        self.ui.dialog = Some(OpenDialog::SettingsUpgrade);
        self.ui.show_dialog(
            &text!(invoke_reset_title),
            &text!(invoke_reset_message),
            &text!(invoke_reset_button),
            &text!(invoke_no),
            false,
        );
    }

    /// Opens files or a folder, for the command line, drag-and-drop, File → Open and pasted
    /// file lists.
    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        if self.ui.dialog == Some(OpenDialog::SettingsUpgrade) {
            return;
        }
        self.leave_then(Leave::Open(paths));
    }

    fn gallery_clicked(&mut self, index: usize) {
        if self.ui.viewer.is_current(index) {
            return;
        }
        self.leave_then(Leave::Gallery(index));
    }

    /// Does `leave` now, or first asks "Discard your changes?" if the image on screen has
    /// unsaved edits. The question is asked through the dispatcher (ARCH-02).
    fn leave_then(&mut self, leave: Leave) {
        if !self.ui.viewer.is_edited() {
            self.ui.leave(leave);
            return;
        }
        if self.ui.dialog.is_some() {
            return; // another question is open
        }
        let name = self.ui.viewer.shown_name().unwrap_or_default();
        if self.dispatcher.confirm_discard(&mut self.ui, &name) {
            self.ui.pending_leave = Some(leave);
        }
    }

    /// The window's close button. Returns true to keep the window open (a question is asked
    /// first, or one is already open).
    fn close_requested(&mut self) -> bool {
        // The About box asks nothing: it simply closes with the window.
        if self.ui.dialog == Some(OpenDialog::About) {
            self.ui.close_about();
        }
        if self.ui.dialog.is_some() || self.ui.system_dialog_open {
            return true;
        }
        if self.ui.viewer.is_edited() {
            self.leave_then(Leave::Close);
            return true;
        }
        false
    }

    /// Esc: closes the tool panel, else stops the slideshow, else leaves full screen.
    fn escape_pressed(&mut self) {
        let command = if self.ui.tool.is_some() {
            Command::ToolAction(ToolAction::Close)
        } else if self.ui.slideshow.is_some() {
            Command::ToggleSlideshow
        } else if self.ui.full_screen {
            Command::ToggleFullScreen
        } else {
            return;
        };
        self.dispatch(command, Source::Hotkey);
    }

    fn slideshow_options_answered(&mut self, confirmed: bool) {
        if self.ui.dialog != Some(OpenDialog::SlideshowOptions) {
            return;
        }
        self.ui.dialog = None;
        let Some(w) = self.ui.window() else { return };
        w.set_slideshow_options_open(false);
        if confirmed {
            let interval = w.get_slideshow_interval().clamp(
                i32::from(*SLIDESHOW_INTERVAL.start()),
                i32::from(*SLIDESHOW_INTERVAL.end()),
            );
            self.ui.settings.slideshow_interval = interval as u8;
            self.ui.settings.slideshow_countdown = w.get_slideshow_countdown();
            self.ui.save_settings();
            self.ui.update_countdown();
        }
    }

    fn command_by_name(&mut self, name: &str, source: CommandSource) {
        let source = match source {
            CommandSource::Menu => Source::Menu,
            CommandSource::Toolbar => Source::Toolbar,
            CommandSource::Mouse => Source::Mouse,
            CommandSource::Dialog => Source::Dialog,
            CommandSource::Tool => Source::Tool,
            CommandSource::Hotkey => Source::Hotkey,
        };
        match name.parse::<Command>() {
            Ok(command) => self.dispatch(command, source),
            Err(e) => log::error!("{e} from {source:?}"),
        }
    }

    pub fn dispatch(&mut self, command: Command, source: Source) {
        if self.ui.system_dialog_open {
            log::debug!("ignored {command}: a system dialog is open");
            return;
        }
        if self.ui.dialog.is_some() && !self.dispatcher.is_confirming() {
            log::debug!("ignored {command}: a question is open");
            return;
        }
        self.dispatcher.dispatch(&mut self.ui, command, source);
        // A menu item or shortcut may have changed something the Settings page shows.
        if self.ui.settings_page.open {
            self.ui.refresh_settings_page();
        }
    }

    fn dialog_answered(&mut self, confirmed: bool) {
        let Some(dialog) = self.ui.dialog.take() else { return };
        let input = self.ui.window().map(|w| w.get_dialog_input().to_string()).unwrap_or_default();
        self.ui.hide_dialog();
        match dialog {
            OpenDialog::Confirmation => {
                self.dispatcher.answer_confirmation(&mut self.ui, confirmed);
            }
            OpenDialog::SettingsUpgrade if confirmed => {
                log::info!("settings reset after upgrade prompt");
                self.ui.settings = Settings::default();
                self.ui.apply_settings();
                self.ui.save_settings();
            }
            OpenDialog::SettingsUpgrade => {
                log::info!("settings upgrade declined; quitting without changes");
                self.ui.saver = None;
                let _ = slint::quit_event_loop();
            }
            OpenDialog::GoTo if confirmed => {
                let count = self.ui.viewer.file_count();
                match input.trim().parse::<usize>() {
                    Ok(n) if self.ui.viewer.go_to(n) => {}
                    _ => self.ui.viewer.set_status(&text!(invoke_enter_number, count as i32)),
                }
            }
            OpenDialog::GoTo => {}
            OpenDialog::MoveShortcut => self.ui.move_shortcut_answered(confirmed),
            OpenDialog::SaveOptions
            | OpenDialog::SlideshowOptions
            | OpenDialog::MouseButtons
            | OpenDialog::About => {}
        }
    }

    // ----- Save As (FMT-02, FMT-03) -----------------------------------------------------

    /// The user picked a file name in the system Save dialog.
    fn save_path_chosen(
        &mut self,
        from: SaveFrom,
        edits_saved: Option<usize>,
        default_ext: &'static str,
        path: PathBuf,
    ) {
        // Windows adds the chosen type's extension itself; elsewhere a bare name gets the
        // suggested one, and then no system dialog has asked about replacing a file.
        let (target, added_extension) = match path.extension() {
            Some(_) => (path, false),
            None => (path.with_extension(default_ext), true),
        };
        let Some(format) = SaveFormat::from_path(&target) else {
            self.ui.set_status(&text!(invoke_save_types_only));
            return;
        };
        let request = SaveRequest {
            from,
            target,
            options: self.ui.settings.save_options(format),
            edits_saved,
        };
        if added_extension {
            let target = request.target.clone();
            std::thread::spawn(move || {
                let exists = target.exists();
                post(move |app| app.save_target_checked(request, exists));
            });
        } else {
            self.save_target_checked(request, false);
        }
    }

    fn save_target_checked(&mut self, request: SaveRequest, exists: bool) {
        let name = display_name(&request.target);
        self.ui.pending_save = Some(request);
        if exists {
            // ARCH-02: replacing a file is confirmed in the dispatcher.
            if !self.dispatcher.confirm_overwrite(&mut self.ui, &name) {
                self.ui.pending_save = None;
            }
            return;
        }
        self.ui.continue_save();
    }

    fn save_options_answered(&mut self, confirmed: bool) {
        if self.ui.dialog != Some(OpenDialog::SaveOptions) {
            return;
        }
        self.ui.dialog = None;
        let Some(w) = self.ui.window() else { return };
        w.set_save_options_open(false);
        let Some(mut request) = self.ui.pending_save.take() else { return };
        if !confirmed {
            self.ui.set_status(&text!(invoke_not_saved));
            return;
        }
        let quality = w.get_save_quality().round().clamp(1.0, 100.0) as u8;
        let o = &mut request.options;
        match o.format {
            SaveFormat::Jpeg => o.jpeg_quality = quality,
            SaveFormat::WebP => {
                o.webp_lossless = w.get_save_webp_mode() == 1;
                o.webp_quality = quality;
            }
            SaveFormat::Tiff => {
                o.tiff_compression = match w.get_save_compression() {
                    1 => TiffCompression::Zip,
                    2 => TiffCompression::None,
                    _ => TiffCompression::Lzw,
                };
            }
            SaveFormat::Png | SaveFormat::Gif => {}
        }
        self.ui.settings.remember_save_options(&request.options);
        self.ui.save_settings();
        self.ui.run_save(request);
    }

    fn save_finished(
        &mut self,
        target: PathBuf,
        edits_saved: Option<usize>,
        result: Result<(), rgview_codecs::SaveError>,
    ) {
        let name = display_name(&target);
        match result {
            Ok(()) => {
                self.ui.viewer.file_saved(&target, edits_saved);
                self.ui.viewer.refresh_status();
                self.ui.set_status(&text!(invoke_saved, name.as_str()));
            }
            Err(e) => {
                self.ui.set_status(&text!(invoke_could_not_save, name.as_str()));
                self.notify(text!(
                    invoke_could_not_save_because,
                    name.as_str(),
                    save_error_text(&e)
                ));
            }
        }
    }
}

impl Ui {
    fn window(&self) -> Option<MainWindow> {
        self.window.upgrade()
    }

    fn apply_settings(&self) {
        let Some(w) = self.window() else { return };
        w.set_theme_mode(match self.settings.theme {
            Theme::System => ThemeMode::System,
            Theme::Light => ThemeMode::Light,
            Theme::Dark => ThemeMode::Dark,
        });
        apply_title_bar_theme(&w, self.settings.theme);
        w.set_show_gallery(self.settings.show_gallery);
        w.set_zoom_fit_mode(self.settings.zoom_mode == ZoomMode::Fit);
        w.set_lock_zoom(self.viewer.lock_zoom);
        w.set_sort_by(match self.settings.sort_by {
            SortBy::Name => 0,
            SortBy::DateTaken => 1,
            SortBy::DateModified => 2,
            SortBy::FileSize => 3,
        });
        w.set_sort_descending(
            self.settings.sort_order == rgview_core::command::SortOrder::Descending,
        );
        w.set_colour_management(self.settings.colour_management);
        w.set_checkerboard_mode(match self.settings.checkerboard_mode {
            CheckerboardMode::None => 0,
            CheckerboardMode::Client => 1,
            CheckerboardMode::Image => 2,
        });
        w.set_background_mode(match self.settings.background {
            Background::Theme => 0,
            Background::Black => 1,
            Background::Grey => 2,
            Background::White => 3,
        });
        w.set_free_pan(self.settings.enable_free_pan);
        w.set_can_associate(rgview_platform::desktop::ASSOCIATIONS_SUPPORTED);
        w.set_can_print(rgview_platform::printing::PRINTING_SUPPORTED);
        w.set_file_watcher(self.settings.enable_file_watcher);
        w.set_jump_to_newest(self.settings.jump_to_newest_file);
    }

    fn save_settings(&self) {
        if let Some(saver) = &self.saver {
            saver.save(self.settings.clone());
        }
    }

    pub fn set_status(&self, text: &str) {
        if let Some(w) = self.window() {
            w.set_status_text(text.into());
        }
    }

    fn show_notice(&self) {
        if let Some(w) = self.window() {
            w.set_notice_text(self.notices.front().cloned().unwrap_or_default().into());
        }
    }

    fn next_notice(&mut self) {
        self.notices.pop_front();
        self.show_notice();
    }

    fn show_dialog(&self, title: &str, message: &str, confirm: &str, cancel: &str, input: bool) {
        if let Some(w) = self.window() {
            w.set_dialog_title(title.into());
            w.set_dialog_message(message.into());
            w.set_dialog_confirm_label(confirm.into());
            w.set_dialog_cancel_label(cancel.into());
            w.set_dialog_show_input(input);
            w.set_dialog_input("".into());
            w.set_dialog_open(true);
        }
    }

    fn hide_dialog(&self) {
        if let Some(w) = self.window() {
            w.set_dialog_open(false);
        }
    }

    fn open_file_dialog(&mut self) {
        let Some(w) = self.window() else { return };
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(text!(invoke_open_dialog_title))
            .add_filter(text!(invoke_images_filter), rgview_codecs::SUPPORTED_EXTENSIONS)
            .set_parent(&w.window().window_handle());
        if let Some(dir) = self.viewer.current_dir() {
            dialog = dialog.set_directory(dir);
        }
        let spawned = slint::spawn_local(async move {
            let picked = dialog.pick_file().await.map(|f| f.path().to_path_buf());
            with_app(move |app| {
                app.ui.system_dialog_open = false;
                if let Some(path) = picked {
                    app.open_paths(vec![path]);
                }
            });
        });
        match spawned {
            Ok(_) => self.system_dialog_open = true,
            Err(e) => log::error!("could not show the Open dialog: {e}"),
        }
    }

    /// Save As (FMT-02): the system Save dialog, offering the six writable types with the
    /// suggested one first. Its "Replace?" question confirms an overwrite (ARCH-02 exception,
    /// the maintainer's decision, 2026-11-25).
    /// With `crop`, saves just the crop selection as a new file (Crop tool, "Save Selection
    /// As…"); the picture on screen keeps its unsaved state.
    fn open_save_dialog(&mut self, crop: Option<Edit>) {
        let (Some(w), Some((from, source, name))) = (self.window(), self.viewer.save_source())
        else {
            return;
        };
        let (from, edits_saved) = match (crop, &from) {
            (Some(c), _) => (from.with_edit(c), None),
            (None, SaveFrom::File { edits, .. } | SaveFrom::Pixels(_, edits)) => {
                let n = edits.len();
                (from, Some(n))
            }
        };
        let ext = SaveFormat::default_extension_for(source.as_deref());
        let mut stem = source
            .as_deref()
            .and_then(|p| p.file_stem())
            .map_or_else(|| name.clone(), |s| s.to_string_lossy().into_owned());
        if crop.is_some() {
            stem.push_str(" cropped");
        }
        let types: [(String, &[&str]); 6] = [
            (text!(invoke_jpeg_filter), &["jpg"]),
            (text!(invoke_png_filter), &["png"]),
            (text!(invoke_gif_filter), &["gif"]),
            (text!(invoke_webp_filter), &["webp"]),
            (text!(invoke_tiff_filter), &["tiff"]),
            (text!(invoke_tif_filter), &["tif"]),
        ];
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(text!(invoke_save_dialog_title))
            .set_file_name(format!("{stem}.{ext}"))
            .set_parent(&w.window().window_handle());
        // The first type listed is the one selected, and gives the default extension.
        for (label, exts) in types.iter().filter(|t| t.1[0] == ext) {
            dialog = dialog.add_filter(label.as_str(), exts);
        }
        for (label, exts) in types.iter().filter(|t| t.1[0] != ext) {
            dialog = dialog.add_filter(label.as_str(), exts);
        }
        if let Some(dir) = source.as_deref().and_then(|p| p.parent()).or(self.viewer.current_dir())
        {
            dialog = dialog.set_directory(dir);
        }
        let spawned = slint::spawn_local(async move {
            let picked = dialog.save_file().await.map(|f| f.path().to_path_buf());
            with_app(move |app| {
                app.ui.system_dialog_open = false;
                if let Some(path) = picked {
                    app.save_path_chosen(from, edits_saved, ext, path);
                }
            });
        });
        match spawned {
            Ok(_) => self.system_dialog_open = true,
            Err(e) => log::error!("could not show the Save dialog: {e}"),
        }
    }

    /// The target is settled: ask for the options if the type has any, then save.
    fn continue_save(&mut self) {
        let Some(request) = &self.pending_save else { return };
        let format = request.options.format;
        if !format.has_options() {
            if let Some(request) = self.pending_save.take() {
                self.run_save(request);
            }
            return;
        }
        let Some(w) = self.window() else { return };
        let o = &request.options;
        let (kind, title, quality) = match format {
            SaveFormat::Jpeg => (0, text!(invoke_save_as_jpeg), o.jpeg_quality),
            SaveFormat::WebP => (1, text!(invoke_save_as_webp), o.webp_quality),
            _ => (2, text!(invoke_save_as_tiff), o.jpeg_quality),
        };
        w.set_save_options_kind(kind);
        w.set_save_options_title(title.into());
        w.set_save_quality(f32::from(quality));
        w.set_save_webp_mode(i32::from(o.webp_lossless));
        w.set_save_compression(match o.tiff_compression {
            TiffCompression::Lzw => 0,
            TiffCompression::Zip => 1,
            TiffCompression::None => 2,
        });
        self.dialog = Some(OpenDialog::SaveOptions);
        w.set_save_options_open(true);
    }

    /// Reads the image again at full quality and writes the new file, on a worker thread.
    fn run_save(&self, request: SaveRequest) {
        let name = display_name(&request.target);
        self.set_status(&text!(invoke_saving, name));
        std::thread::Builder::new()
            .name("save".into())
            .spawn(move || {
                let started = Instant::now();
                let result = request
                    .from
                    .load()
                    .and_then(|s| rgview_codecs::save(&s, &request.target, &request.options));
                match &result {
                    Ok(()) => log::info!(
                        "saved {} ({:?}) in {} ms",
                        request.target.display(),
                        request.options,
                        started.elapsed().as_millis()
                    ),
                    Err(e) => log::error!("could not save {}: {e}", request.target.display()),
                }
                post(move |app| app.save_finished(request.target, request.edits_saved, result));
            })
            .expect("failed to start a save");
    }

    /// Follows the monitor the window is on, and its colour profile (spec 4.2, colour
    /// management). Windows only; elsewhere RGView uses sRGB for now.
    fn start_display_watch(&self) {
        let Some(hwnd) = self.window().and_then(|w| native_window(&w)) else { return };
        let spawned = std::thread::Builder::new().name("display-profile".into()).spawn(move || {
            let mut last: Option<Option<PathBuf>> = None;
            loop {
                let path = rgview_platform::display_profile_path(Some(hwnd));
                if last.as_ref() != Some(&path) {
                    log::info!("display profile: {path:?}");
                    let bytes = path.as_ref().and_then(|p| std::fs::read(p).ok());
                    last = Some(path);
                    post(move |app| app.ui.display_profile_changed(bytes));
                }
                std::thread::sleep(DISPLAY_CHECK);
            }
        });
        if let Err(e) = spawned {
            log::warn!("could not watch the display profile: {e}");
        }
    }

    /// Cache upkeep (spec section 8): every 2 s, trims the cache to the photo on screen and the
    /// two either side when nothing has been shown for 60 s or the window is minimised, and
    /// re-checks the budget against the RAM free at each trim and once a minute.
    fn start_memory_upkeep(&mut self) {
        self.memory.timer.start(slint::TimerMode::Repeated, MEMORY_TICK, || {
            with_app(|app| app.ui.memory_tick());
        });
    }

    fn memory_tick(&mut self) {
        let Some(w) = self.window() else { return };
        let loader = self.viewer.loader().clone();
        let idle = self.viewer.idle_for() >= TRIM_AFTER_IDLE;
        // Slint updates its own flag only on some window events, so ask Windows as well.
        let minimised = w.window().is_minimized()
            || native_window(&w).is_some_and(rgview_platform::is_minimised);
        if minimised != self.memory.minimised {
            log::debug!("window {}", if minimised { "minimised" } else { "restored" });
            self.memory.minimised = minimised;
        }
        if minimised || idle {
            let (before, after) = loader.trim_cache(&self.viewer.neighbour_paths());
            if !self.memory.trimmed || after < before {
                loader.update_budget();
                self.memory.last_budget_check = Instant::now();
            }
            self.memory.trimmed = true;
        } else {
            self.memory.trimmed = false;
        }
        if self.memory.last_budget_check.elapsed() >= BUDGET_CHECK {
            loader.update_budget();
            self.memory.last_budget_check = Instant::now();
        }
    }

    fn display_profile_changed(&mut self, profile: Option<Vec<u8>>) {
        if self.viewer.loader().set_display_profile(profile) {
            self.viewer.colour_changed();
        }
    }

    /// Paste (spec 4.2): files copied in the file manager open like a drop; copied pixels
    /// open as an unsaved image, which Save As saves as PNG by default (FMT-04).
    fn paste(&self) {
        self.set_status(&text!(invoke_pasting));
        let loader = self.viewer.loader().clone();
        std::thread::spawn(move || {
            let result = read_clipboard();
            // Pasted pixels are taken as sRGB and converted to the display's colours here, off
            // the UI thread; the pixels as pasted are kept for saving.
            let pasted = match &result {
                Clipboard::Image(original) => {
                    let original = Arc::new(original.clone());
                    let image = Arc::new(unsaved_image(&loader, &original));
                    Some((original, image))
                }
                _ => None,
            };
            post(move |app| match (result, pasted) {
                (_, Some((original, image))) => {
                    app.leave_then(Leave::Pasted(original, image));
                }
                (Clipboard::Files(paths), _) => app.open_paths(paths),
                (Clipboard::Image(_) | Clipboard::Nothing, _) => {
                    app.ui.set_status(&text!(invoke_clipboard_empty));
                }
                (Clipboard::Error(e), _) => {
                    app.ui.set_status(&text!(invoke_clipboard_error, e));
                }
            });
        });
    }

    /// Leaves the image on screen (any unsaved edits have been confirmed away).
    fn leave(&mut self, leave: Leave) {
        match leave {
            Leave::Open(paths) => self.viewer.open_paths(paths),
            Leave::Gallery(index) => self.viewer.gallery_clicked(index),
            Leave::Pasted(original, image) => {
                self.viewer.show_unsaved(original, image, &text!(invoke_pasted_image));
            }
            Leave::Close => {
                let _ = slint::quit_event_loop();
            }
        }
    }

    // ----- Tools (spec 4.3) ------------------------------------------------------------

    /// Opens a tool in the panel; the same tool again closes it.
    fn open_tool(&mut self, tool: Tool) {
        if self.tool == Some(tool) {
            self.close_tool();
            return;
        }
        let Some(w) = self.window() else { return };
        self.tool = Some(tool);
        w.set_open_tool(match tool {
            Tool::CropImage => 1,
            Tool::ImageResizer => 2,
            Tool::ColorPicker => 3,
            Tool::FrameNav => 4,
        });
        self.viewer.set_pointer_mode(match tool {
            Tool::CropImage => PointerMode::Crop,
            Tool::ColorPicker => PointerMode::Pick,
            Tool::ImageResizer | Tool::FrameNav => PointerMode::Pan,
        });
        match tool {
            Tool::CropImage => {
                w.set_crop_aspect(0);
                self.viewer.set_crop_aspect(None);
            }
            Tool::ImageResizer => {
                w.set_resize_unit(0);
                w.set_resize_lock(true);
                w.set_resize_method(0);
                self.resize_unit = 0;
                self.reset_resize_fields();
            }
            Tool::ColorPicker | Tool::FrameNav => {}
        }
        self.viewer.refresh_status();
    }

    fn close_tool(&mut self) {
        self.tool = None;
        self.viewer.set_pointer_mode(PointerMode::Pan);
        if let Some(w) = self.window() {
            w.set_open_tool(0);
        }
    }

    fn tool_action(&mut self, action: ToolAction) {
        match action {
            ToolAction::Close => self.close_tool(),
            ToolAction::Crop => {
                if let Some(crop) = self.viewer.crop_edit() {
                    self.viewer.apply_edit(crop);
                }
            }
            ToolAction::CopySelection => {
                if let Some(crop) = self.viewer.crop_edit() {
                    self.copy_image(Some(crop));
                }
            }
            ToolAction::SaveSelection => {
                if let Some(crop) = self.viewer.crop_edit() {
                    self.open_save_dialog(Some(crop));
                }
            }
            ToolAction::Resize => self.resize(),
            ToolAction::ExportFrames => self.export_frames(),
        }
    }

    fn crop_aspect_changed(&mut self) {
        let Some(w) = self.window() else { return };
        self.viewer.set_crop_aspect(match w.get_crop_aspect() {
            1 => Some(1.0),
            2 => Some(3.0 / 2.0),
            3 => Some(4.0 / 3.0),
            4 => Some(16.0 / 9.0),
            _ => None,
        });
    }

    /// Resize fields back to the picture's size (or 100%).
    fn reset_resize_fields(&self) {
        let (Some(w), Some((iw, ih))) = (self.window(), self.viewer.image_size()) else { return };
        if self.resize_unit == 1 {
            w.set_resize_width("100".into());
            w.set_resize_height("100".into());
        } else {
            w.set_resize_width(iw.to_string().into());
            w.set_resize_height(ih.to_string().into());
        }
        self.update_resize_preview();
    }

    /// A Resize field changed: with "Keep proportions", the other one follows.
    fn resize_edited(&mut self, which: i32) {
        let (Some(w), Some((iw, ih))) = (self.window(), self.viewer.image_size()) else { return };
        let unit = w.get_resize_unit();
        if which == 2 && unit != self.resize_unit {
            self.resize_unit = unit;
            self.reset_resize_fields();
            return;
        }
        if w.get_resize_lock() {
            let percent = unit == 1;
            let follow = |v: f64, from: u32, to: u32| {
                if percent { v.round() } else { (v * f64::from(to) / f64::from(from)).round() }
            };
            if which == 1 {
                if let Ok(h) = w.get_resize_height().trim().parse::<f64>() {
                    w.set_resize_width(format!("{}", follow(h, ih, iw)).into());
                }
            } else if let Ok(width) = w.get_resize_width().trim().parse::<f64>() {
                w.set_resize_height(format!("{}", follow(width, iw, ih)).into());
            }
        }
        self.update_resize_preview();
    }

    /// The size the Resize fields ask for, or why it cannot be used.
    fn resize_target(&self) -> Result<(u32, u32), String> {
        let (Some(w), Some((iw, ih))) = (self.window(), self.viewer.image_size()) else {
            return Err(text!(invoke_open_image_first));
        };
        let parse = |t: slint::SharedString| t.trim().parse::<f64>().ok().filter(|v| *v > 0.0);
        let (Some(a), Some(b)) = (parse(w.get_resize_width()), parse(w.get_resize_height())) else {
            return Err(text!(invoke_enter_size));
        };
        let (tw, th) = if w.get_resize_unit() == 1 {
            ((f64::from(iw) * a / 100.0).round(), (f64::from(ih) * b / 100.0).round())
        } else {
            (a.round(), b.round())
        };
        let max = f64::from(rgview_codecs::MAX_DIMENSION);
        if !(1.0..=max).contains(&tw) || !(1.0..=max).contains(&th) {
            return Err(text!(invoke_size_range));
        }
        if tw * th * 4.0 > rgview_codecs::MAX_ALLOC_BYTES as f64 {
            return Err(text!(invoke_size_too_large));
        }
        Ok((tw as u32, th as u32))
    }

    fn update_resize_preview(&self) {
        let Some(w) = self.window() else { return };
        match self.resize_target() {
            Ok((tw, th)) => {
                let mp = f64::from(tw) * f64::from(th) / 1_000_000.0;
                w.set_resize_preview(
                    text!(invoke_new_size, tw.to_string(), th.to_string(), format!("{mp:.1}"))
                        .into(),
                );
                w.set_resize_valid(true);
            }
            Err(message) => {
                w.set_resize_preview(message.into());
                w.set_resize_valid(false);
            }
        }
    }

    fn resize(&mut self) {
        let (Some(w), Ok((width, height))) = (self.window(), self.resize_target()) else { return };
        let resample = match w.get_resize_method() {
            1 => Resample::Bicubic,
            2 => Resample::Bilinear,
            3 => Resample::Nearest,
            _ => Resample::Lanczos,
        };
        self.viewer.apply_edit(Edit::Resize { width, height, resample });
        // The fields now describe the new size.
        if self.resize_unit == 1 {
            w.set_resize_width("100".into());
            w.set_resize_height("100".into());
        } else {
            w.set_resize_width(width.to_string().into());
            w.set_resize_height(height.to_string().into());
        }
        w.set_resize_preview(text!(invoke_resized, width.to_string(), height.to_string()).into());
        w.set_resize_valid(false);
    }

    // ----- Clipboard, delete -----------------------------------------------------------

    fn copy_text(&self, text: String) {
        std::thread::spawn(move || {
            let result = arboard::Clipboard::new().and_then(|mut c| c.set_text(text.clone()));
            post(move |app| match result {
                Ok(()) => app.ui.set_status(&text!(invoke_copied, text)),
                Err(e) => app.ui.set_status(&text!(invoke_could_not_copy, e.to_string())),
            });
        });
    }

    /// Copies the picture (with its edits, and the crop selection if given) at full quality.
    fn copy_image(&self, crop: Option<Edit>) {
        let Some((from, _, _)) = self.viewer.save_source() else { return };
        let from = match crop {
            Some(c) => from.with_edit(c),
            None => from,
        };
        self.set_status(&text!(invoke_copying));
        std::thread::spawn(move || {
            // The reason for a failure stays as data until it is put into words on the UI thread.
            enum Failed {
                Load(rgview_codecs::SaveError),
                Clipboard(String),
            }
            let result = from.load().map_err(Failed::Load).and_then(|source| {
                let rgba = source.image.to_rgba8();
                let image = arboard::ImageData {
                    width: rgba.width() as usize,
                    height: rgba.height() as usize,
                    bytes: rgba.into_raw().into(),
                };
                arboard::Clipboard::new()
                    .and_then(|mut c| c.set_image(image))
                    .map_err(|e| Failed::Clipboard(e.to_string()))
            });
            post(move |app| {
                let reason = match result {
                    Ok(()) => return app.ui.set_status(&text!(invoke_copied_image)),
                    Err(Failed::Load(e)) => save_error_text(&e),
                    Err(Failed::Clipboard(e)) => e,
                };
                app.ui.set_status(&text!(invoke_could_not_copy_image, reason));
            });
        });
    }

    /// Moves the file on screen to the Recycle Bin (confirmed in the dispatcher, AT-08).
    fn delete_current(&self) {
        let Some(path) = self.viewer.shown_path() else { return };
        let name = display_name(&path);
        self.set_status(&text!(invoke_deleting, name.as_str()));
        std::thread::spawn(move || {
            let result = trash::delete(&path);
            post(move |app| match result {
                Ok(()) => {
                    log::info!("moved {} to the recycle bin", path.display());
                    app.ui.viewer.file_deleted(&path);
                    app.ui.set_status(&text!(invoke_moved_to_bin, name));
                }
                Err(e) => {
                    log::error!("could not delete {}: {e}", path.display());
                    app.notify(text!(invoke_could_not_move_to_bin, name, e.to_string()));
                }
            });
        });
    }

    // ----- Full screen and slideshow (spec 4.2) ----------------------------------------

    fn set_full_screen(&mut self, on: bool) {
        let Some(w) = self.window() else { return };
        self.full_screen = on;
        w.window().set_fullscreen(on);
        w.set_chrome_hidden(on);
    }

    fn start_slideshow(&mut self) {
        let was_full_screen = self.full_screen;
        self.set_full_screen(true);
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            with_app(|app| app.ui.slideshow_tick());
        });
        let remaining = self.settings.slideshow_interval.clamp(1, 60);
        self.slideshow = Some(Slideshow { _timer: timer, remaining, was_full_screen });
        self.update_countdown();
        log::info!("slideshow started, {remaining} s per image");
    }

    fn stop_slideshow(&mut self) {
        let Some(show) = self.slideshow.take() else { return };
        self.set_full_screen(show.was_full_screen);
        self.update_countdown();
        log::info!("slideshow stopped");
    }

    fn slideshow_tick(&mut self) {
        let interval = self.settings.slideshow_interval.clamp(1, 60);
        let edited = self.viewer.is_edited();
        let Some(show) = &mut self.slideshow else { return };
        show.remaining = show.remaining.saturating_sub(1);
        if show.remaining == 0 {
            show.remaining = interval;
            log::debug!("slideshow: next image");
            // An image edited during the slideshow is not left behind unsaved.
            if !edited && !self.viewer.advance_slideshow() {
                self.stop_slideshow();
                return;
            }
        }
        self.update_countdown();
    }

    fn update_countdown(&self) {
        let Some(w) = self.window() else { return };
        let text = match &self.slideshow {
            Some(show) if self.settings.slideshow_countdown => show.remaining.to_string(),
            _ => String::new(),
        };
        w.set_countdown_text(text.into());
    }

    // ----- Frames tool -----------------------------------------------------------------

    /// Saves every frame or page, with the edits, as PNG files in a chosen folder. Existing
    /// files are never replaced: a number is added to the name instead.
    fn export_frames(&mut self) {
        let (Some(w), Some(path), Some((from, _, _))) =
            (self.window(), self.viewer.shown_path(), self.viewer.save_source())
        else {
            return;
        };
        let edits = match from {
            SaveFrom::File { edits, .. } | SaveFrom::Pixels(_, edits) => edits,
        };
        let word = match self.viewer.frames() {
            Some((FrameKind::Pages, _)) => "page",
            _ => "frame",
        };
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(text!(invoke_export_dialog_title))
            .set_parent(&w.window().window_handle());
        if let Some(dir) = path.parent() {
            dialog = dialog.set_directory(dir);
        }
        let spawned = slint::spawn_local(async move {
            let folder = dialog.pick_folder().await.map(|f| f.path().to_path_buf());
            with_app(move |app| {
                app.ui.system_dialog_open = false;
                if let Some(folder) = folder {
                    app.ui.run_export(path, edits, folder, word);
                }
            });
        });
        match spawned {
            Ok(_) => self.system_dialog_open = true,
            Err(e) => log::error!("could not show the folder dialog: {e}"),
        }
    }

    fn run_export(&self, path: PathBuf, edits: Vec<Edit>, folder: PathBuf, word: &'static str) {
        self.set_status(&text!(invoke_exporting));
        std::thread::spawn(move || {
            let stem =
                path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let result = rgview_codecs::load_all_for_saving(&path)
                .map_err(rgview_codecs::SaveError::Read)
                .and_then(|frames| {
                    let options = SaveOptions::new(SaveFormat::Png);
                    for (i, source) in frames.into_iter().enumerate() {
                        // File names stay in English, like the frame numbers, so they sort
                        // and match whatever language the app is in.
                        let base = format!("{stem} {word} {:03}", i + 1);
                        let target = unused_name(&folder, &base, "png");
                        rgview_codecs::save(&source.edited(&edits), &target, &options)?;
                    }
                    Ok(())
                });
            post(move |app| {
                let pages = word == "page";
                let folder = folder.display().to_string();
                match result {
                    Ok(()) if pages => app.ui.set_status(&text!(invoke_exported_pages, folder)),
                    Ok(()) => app.ui.set_status(&text!(invoke_exported_frames, folder)),
                    Err(e) if pages => {
                        app.notify(text!(invoke_could_not_export_pages, save_error_text(&e)));
                    }
                    Err(e) => {
                        app.notify(text!(invoke_could_not_export_frames, save_error_text(&e)));
                    }
                }
            });
        });
    }

    /// Why a command cannot run right now, if it cannot. `None` means it can.
    fn unavailable_reason(&self, command: Command) -> Option<String> {
        use Command::*;
        let needs_list = || text!(invoke_open_folder_first);
        let needs_image = || text!(invoke_open_image_first);
        let one_frame = || text!(invoke_only_one_frame);
        let save_first = || text!(invoke_save_to_file_first);
        match command {
            SetTheme(_) | ToggleGallery | Exit | OpenFile | PasteImage | ToggleLockZoom => None,
            ToggleColorManagement | SetSortBy(_) | SetSortOrder(_) => None,
            SaveAs => (!self.viewer.has_image()).then(needs_image),
            ViewNextFrame | ViewPreviousFrame => match self.viewer.frames() {
                None => Some(needs_image()),
                Some((FrameKind::Still, _)) => Some(one_frame()),
                Some(_) => None,
            },
            ToggleAnimation => match self.viewer.frames() {
                None => Some(needs_image()),
                Some((FrameKind::Animation, _)) => None,
                Some(_) => Some(text!(invoke_not_animated)),
            },
            ViewNext | ViewPrevious | ViewFirst | ViewLast | GoTo => {
                (!self.viewer.has_list()).then(needs_list)
            }
            ViewNextFolder | ViewPreviousFolder => {
                self.viewer.current_dir().is_none().then(needs_list)
            }
            ZoomIn | ZoomOut | SetZoomMode(_) | CopyImage | Rotate(_) | Flip(_) => {
                (!self.viewer.has_image()).then(needs_image)
            }
            SetZoomForMouseClick | PanToLeft | PanToRight | PanToTop | PanToBottom | PanLeft
            | PanRight | PanUp | PanDown => (!self.viewer.has_image()).then(needs_image),
            ToggleFreePan | ToggleFileWatcher | ToggleJumpToNewest | ChooseEditor
            | MouseButtons | OpenContextMenu | OpenSettings | CheckForUpdates | About => None,
            SaveAsPdf | SetDesktopBackground => (!self.viewer.has_image()).then(needs_image),
            Print if !rgview_platform::printing::PRINTING_SUPPORTED => {
                Some(text!(invoke_not_available, command.to_string()))
            }
            Print => (!self.viewer.has_image()).then(needs_image),
            SetDefaultViewer if !rgview_platform::desktop::ASSOCIATIONS_SUPPORTED => {
                Some(text!(invoke_not_available, command.to_string()))
            }
            SetDefaultViewer => None,
            OpenEditingApp => match self.viewer.shown_path() {
                Some(_) => None,
                None if self.viewer.has_image() => Some(save_first()),
                None => Some(needs_image()),
            },
            OpenTool(Tool::FrameNav) => match self.viewer.frames() {
                None => Some(needs_image()),
                Some((FrameKind::Still, _)) => Some(one_frame()),
                Some(_) => None,
            },
            OpenTool(_) => (!self.viewer.has_image()).then(needs_image),
            CopyImagePath | Delete => match self.viewer.shown_path() {
                Some(_) => None,
                None if self.viewer.has_image() => Some(text!(invoke_not_saved_to_file)),
                None => Some(needs_image()),
            },
            ToggleFullScreen | SetCheckerboard(_) | SetBackgroundColor(_) | SlideshowOptions => {
                None
            }
            ToggleSlideshow if self.slideshow.is_some() => None,
            ToggleSlideshow => (!self.viewer.has_list()).then(needs_list),
            ToolAction(self::ToolAction::Close) => None,
            ToolAction(
                self::ToolAction::Crop
                | self::ToolAction::CopySelection
                | self::ToolAction::SaveSelection,
            ) => match (self.tool, self.viewer.crop_edit()) {
                (Some(Tool::CropImage), Some(_)) => None,
                _ => Some(text!(invoke_select_area_first)),
            },
            ToolAction(self::ToolAction::Resize) => match self.resize_target() {
                Ok(_) if self.tool == Some(Tool::ImageResizer) => None,
                Ok(_) => Some(text!(invoke_open_resize_first)),
                Err(message) => Some(message),
            },
            ToolAction(self::ToolAction::ExportFrames) => match self.viewer.shown_path() {
                Some(_) => None,
                None => Some(save_first()),
            },
            CopyColor(_) => {
                self.viewer.picked_colour().is_none().then(|| text!(invoke_picker_first))
            }
        }
    }
}

impl Handler for Ui {
    fn check_available(&mut self, command: Command) -> bool {
        // Zoom mode can always be chosen; it applies to the next image even with none open.
        if let Command::SetZoomMode(mode) = command
            && !self.viewer.has_image()
        {
            self.settings.zoom_mode = mode;
            self.viewer.zoom_mode = mode;
            self.apply_settings();
            self.save_settings();
            return false;
        }
        match self.unavailable_reason(command) {
            Some(reason) => {
                self.set_status(&reason);
                false
            }
            None => true,
        }
    }

    /// Delete asks first (ARCH-02), except from a mouse button when the user turned that off
    /// (PRO-MOUSE-04); commands that leave an image with unsaved edits ask "Discard your
    /// changes?" (the maintainer's decision, 2026-11-25).
    fn confirmation_for(&mut self, command: Command, source: Source) -> Option<Confirmation> {
        use Command::*;
        if command == Delete && source == Source::Mouse && !self.settings.confirm_mouse_delete {
            return None;
        }
        if let Some(c) = command.confirmation() {
            return Some(c);
        }
        if !self.viewer.is_edited() {
            return None;
        }
        let leaves = match command {
            ViewNext => self.viewer.can_step(1),
            ViewPrevious => self.viewer.can_step(-1),
            ViewFirst | ViewLast | GoTo | ViewNextFolder | ViewPreviousFolder | Exit => true,
            ToggleSlideshow => self.slideshow.is_none(),
            _ => false,
        };
        let name = self.viewer.shown_name().unwrap_or_default();
        leaves.then(|| Confirmation::discard(&name))
    }

    fn ask_confirmation(&mut self, c: &Confirmation) {
        self.dialog = Some(OpenDialog::Confirmation);
        let (title, message, confirm) = match c {
            Confirmation::Delete => (
                text!(invoke_delete_title),
                text!(invoke_delete_message),
                text!(invoke_delete_button),
            ),
            Confirmation::Overwrite { file_name } => (
                text!(invoke_replace_title),
                text!(invoke_replace_message, file_name.as_str()),
                text!(invoke_replace_button),
            ),
            Confirmation::Discard { file_name } => (
                text!(invoke_discard_title),
                text!(invoke_discard_message, file_name.as_str()),
                text!(invoke_discard_button),
            ),
        };
        self.show_dialog(&title, &message, &confirm, &text!(invoke_cancel), false);
    }

    fn execute(&mut self, command: Command) {
        use Command::*;
        match command {
            SetTheme(theme) => {
                self.settings.theme = theme;
                self.apply_settings();
                self.save_settings();
            }
            ToggleGallery => {
                self.settings.show_gallery = !self.settings.show_gallery;
                self.apply_settings();
                self.save_settings();
            }
            Exit => {
                let _ = slint::quit_event_loop();
            }
            OpenFile => self.open_file_dialog(),
            SaveAs => self.open_save_dialog(None),
            Rotate(RotateDirection::Left) => self.viewer.apply_edit(Edit::RotateLeft),
            Rotate(RotateDirection::Right) => self.viewer.apply_edit(Edit::RotateRight),
            Flip(FlipAxis::Horizontal) => self.viewer.apply_edit(Edit::FlipHorizontal),
            Flip(FlipAxis::Vertical) => self.viewer.apply_edit(Edit::FlipVertical),
            OpenTool(tool) => self.open_tool(tool),
            ToolAction(action) => self.tool_action(action),
            CopyColor(format) => {
                if let Some(px) = self.viewer.picked_colour() {
                    let text = match format {
                        ColorFormat::Hex => colour_text::hex(px),
                        ColorFormat::Rgb => colour_text::rgb(px),
                        ColorFormat::Hsl => colour_text::hsl(px),
                    };
                    self.copy_text(text);
                }
            }
            CopyImage => self.copy_image(None),
            CopyImagePath => {
                if let Some(path) = self.viewer.shown_path() {
                    self.copy_text(path.display().to_string());
                }
            }
            Delete => self.delete_current(),
            ToggleFullScreen => {
                if self.slideshow.is_some() {
                    self.stop_slideshow();
                }
                self.set_full_screen(!self.full_screen);
            }
            ToggleSlideshow => {
                if self.slideshow.is_some() {
                    self.stop_slideshow();
                } else {
                    self.start_slideshow();
                }
            }
            SlideshowOptions => {
                let Some(w) = self.window() else { return };
                w.set_slideshow_interval(i32::from(self.settings.slideshow_interval));
                w.set_slideshow_countdown(self.settings.slideshow_countdown);
                self.dialog = Some(OpenDialog::SlideshowOptions);
                w.set_slideshow_options_open(true);
            }
            SetCheckerboard(mode) => {
                self.settings.checkerboard_mode = mode;
                self.viewer.set_checkerboard(mode);
                self.apply_settings();
                self.save_settings();
            }
            SetBackgroundColor(background) => {
                self.settings.background = background;
                self.apply_settings();
                self.save_settings();
            }
            ToggleColorManagement => {
                self.settings.colour_management = !self.settings.colour_management;
                let on = self.settings.colour_management;
                if self.viewer.loader().set_colour_management(on) {
                    self.viewer.colour_changed();
                }
                self.apply_settings();
                self.save_settings();
                self.set_status(&if on {
                    text!(invoke_colour_management_on)
                } else {
                    text!(invoke_colour_management_off)
                });
            }
            ViewNextFrame | ViewPreviousFrame => {
                let step = if command == ViewNextFrame { 1 } else { -1 };
                if let Some(message) = self.viewer.step_frame(step) {
                    self.set_status(&message);
                }
            }
            ToggleAnimation => self.viewer.toggle_animation(),
            PasteImage => self.paste(),
            ViewNext | ViewPrevious => {
                let step = if command == ViewNext { 1 } else { -1 };
                if let Some(message) = self.viewer.step(step) {
                    self.set_status(&message);
                }
            }
            ViewFirst => self.viewer.first(),
            ViewLast => self.viewer.last(),
            GoTo => {
                let count = self.viewer.file_count();
                self.dialog = Some(OpenDialog::GoTo);
                self.show_dialog(
                    &text!(invoke_go_to_title),
                    &text!(invoke_go_to_message, count as i32),
                    &text!(invoke_go_button),
                    &text!(invoke_cancel),
                    true,
                );
            }
            ViewNextFolder => self.viewer.adjacent_folder(true),
            ViewPreviousFolder => self.viewer.adjacent_folder(false),
            ZoomIn => self.viewer.zoom_in(),
            ZoomOut => self.viewer.zoom_out(),
            SetZoomMode(mode) => {
                self.viewer.set_zoom_mode(mode);
                self.settings.zoom_mode = mode;
                self.apply_settings();
                self.save_settings();
            }
            ToggleLockZoom => {
                self.viewer.lock_zoom = !self.viewer.lock_zoom;
                self.apply_settings();
            }
            SetZoomForMouseClick => self.viewer.zoom_for_click(self.click_position()),
            PanToLeft => self.viewer.pan_to_edge(-1, 0),
            PanToRight => self.viewer.pan_to_edge(1, 0),
            PanToTop => self.viewer.pan_to_edge(0, -1),
            PanToBottom => self.viewer.pan_to_edge(0, 1),
            PanLeft => self.viewer.pan_step(-1, 0),
            PanRight => self.viewer.pan_step(1, 0),
            PanUp => self.viewer.pan_step(0, -1),
            PanDown => self.viewer.pan_step(0, 1),
            ToggleFreePan => self.toggle_free_pan(),
            OpenContextMenu => self.show_context_menu(),
            ToggleFileWatcher => self.toggle_file_watcher(),
            ToggleJumpToNewest => self.toggle_jump_to_newest(),
            OpenEditingApp => self.open_in_editor(),
            ChooseEditor => self.choose_editor(false),
            MouseButtons => self.open_mouse_buttons(),
            SetDesktopBackground => self.set_wallpaper(),
            SaveAsPdf => self.save_as_pdf(),
            Print => self.print_current(),
            CheckForUpdates => self.check_for_updates(),
            About => self.open_about(),
            SetDefaultViewer => self.make_default_viewer(),
            OpenSettings => {
                if self.settings_page.open {
                    self.close_settings();
                } else {
                    self.open_settings();
                }
            }
            SetSortBy(by) => {
                self.settings.sort_by = by;
                self.viewer.set_sort(by, self.settings.sort_order);
                self.apply_settings();
                self.save_settings();
            }
            SetSortOrder(order) => {
                self.settings.sort_order = order;
                self.viewer.set_sort(self.settings.sort_by, order);
                self.apply_settings();
                self.save_settings();
            }
        }
    }

    fn overwrite_answered(&mut self, confirmed: bool) {
        if confirmed {
            self.continue_save();
        } else {
            self.pending_save = None;
            self.set_status(&text!(invoke_not_saved));
        }
    }

    fn discard_answered(&mut self, confirmed: bool) {
        match (self.pending_leave.take(), confirmed) {
            (Some(leave), true) => self.leave(leave),
            _ => self.set_status(&text!(invoke_changes_kept)),
        }
    }
}

enum Clipboard {
    Files(Vec<PathBuf>),
    Image(rgview_codecs::DecodedImage),
    Nothing,
    Error(String),
}

/// Reads the clipboard on a worker thread.
fn read_clipboard() -> Clipboard {
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => return Clipboard::Error(e.to_string()),
    };
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        return Clipboard::Files(files);
    }
    match clipboard.get_image() {
        Ok(image) => {
            let (w, h) = (image.width as u32, image.height as u32);
            if image.bytes.len() != w as usize * h as usize * 4 {
                return Clipboard::Error("unexpected image format".into());
            }
            Clipboard::Image(rgview_codecs::DecodedImage::new(w, h, image.bytes.into_owned()))
        }
        Err(arboard::Error::ContentNotAvailable) => Clipboard::Nothing,
        Err(e) => Clipboard::Error(e.to_string()),
    }
}

/// `folder/base.ext`, or `folder/base (2).ext` and so on if that exists. Worker threads only.
fn unused_name(folder: &std::path::Path, base: &str, ext: &str) -> PathBuf {
    let first = folder.join(format!("{base}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| folder.join(format!("{base} ({n}).{ext}")))
        .find(|p| !p.exists())
        .expect("some name is free")
}

/// How often the display profile is checked, to notice the window moving to another monitor.
const DISPLAY_CHECK: Duration = Duration::from_secs(2);

/// Cache upkeep (spec section 8; the maintainer's decision, 2026-11-26).
const MEMORY_TICK: Duration = Duration::from_secs(2);
const TRIM_AFTER_IDLE: Duration = Duration::from_secs(60);
const BUDGET_CHECK: Duration = Duration::from_secs(60);

/// See [`Ui::start_memory_upkeep`].
struct MemoryUpkeep {
    timer: slint::Timer,
    /// The cache has been trimmed since the last navigation (or minimising).
    trimmed: bool,
    minimised: bool,
    last_budget_check: Instant,
}

impl Default for MemoryUpkeep {
    fn default() -> Self {
        MemoryUpkeep {
            timer: slint::Timer::default(),
            trimmed: false,
            minimised: false,
            last_budget_check: Instant::now(),
        }
    }
}

/// Windows 11: the title bar follows a forced Light or Dark theme, not only the system one
/// (Phase 5). Does nothing before the window exists; called again once it is shown.
pub fn apply_title_bar_theme(w: &MainWindow, theme: Theme) {
    let Some(hwnd) = native_window(w) else { return };
    let dark = match theme {
        Theme::System => None,
        Theme::Light => Some(false),
        Theme::Dark => Some(true),
    };
    rgview_platform::set_title_bar_dark(hwnd, dark);
}

/// The window's Windows handle (`HWND`), or `None` on other systems.
fn native_window(w: &MainWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = w.window().window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// A decoding problem in words (NFR-I18N-01).
pub fn decode_problem_text(p: &rgview_codecs::DecodeProblem) -> String {
    use rgview_codecs::DecodeProblem::*;
    match p {
        Unsupported => text!(invoke_error_unsupported),
        Gone => text!(invoke_error_gone),
        Unreadable(detail) => text!(invoke_error_unreadable, detail.as_str()),
        Damaged(detail) => text!(invoke_error_damaged, detail.as_str()),
        TooLarge => text!(invoke_error_too_large),
        Crashed => text!(invoke_error_crashed),
    }
}

/// A save problem in words (NFR-I18N-01).
pub fn save_error_text(e: &rgview_codecs::SaveError) -> String {
    use rgview_codecs::SaveError::*;
    match e {
        Read(d) => text!(invoke_error_read_again, decode_problem_text(&d.problem())),
        Io(io) => text!(invoke_error_write, io.to_string()),
        TooLarge { format, max } => {
            // 65535 → "65,535": digits grouped in threes, as Australians write them.
            let digits = max.to_string();
            let mut grouped = String::new();
            for (i, c) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i) % 3 == 0 {
                    grouped.push(',');
                }
                grouped.push(c);
            }
            text!(invoke_error_too_large_for, *format, grouped)
        }
        Encode(detail) => text!(invoke_error_encode, detail.as_str()),
    }
}
