// SPDX-License-Identifier: GPL-3.0-or-later
//! The Settings page (spec 4.4; the maintainer's decisions, 2026-11-26): fills the page from the settings,
//! applies and saves each change at once, and runs the Keyboard page's shortcut editing.

use std::collections::BTreeMap;

use rgview_core::command::{Background, CheckerboardMode, Command, ZoomMode};
use rgview_core::settings::{
    MouseClickActions, PixelSharpFrom, RendererChoice, Theme, WheelAction, WheelActions,
};
use rgview_core::shortcuts::{self, RESERVED_KEYS};
use slint::{ModelRc, SharedString, StandardListViewItem, VecModel};

use super::*;
use crate::keys;

/// A shortcut waiting for "Move it?" (spec 4.4): the command it goes to, the keys, and the
/// command that has them now.
pub(super) struct MoveShortcut {
    pub(super) to: Command,
    pub(super) keys: String,
    pub(super) from: Command,
}

#[derive(Default)]
pub(super) struct SettingsPageState {
    pub(super) open: bool,
    /// The command a new shortcut is being pressed for.
    capturing: Option<Command>,
    /// Every command, in the order the Keyboard page lists them.
    commands: Vec<Command>,
    pub(super) pending_move: Option<MoveShortcut>,
}

fn wheel_name(a: WheelAction) -> String {
    match a {
        WheelAction::Zoom => text!(invoke_wheel_zoom),
        WheelAction::NextPrevious => text!(invoke_wheel_next_previous),
        WheelAction::PanUpDown => text!(invoke_wheel_pan_up_down),
        WheelAction::PanLeftRight => text!(invoke_wheel_pan_left_right),
        WheelAction::None => text!(invoke_wheel_nothing),
    }
}

fn wheel_index(a: WheelAction) -> i32 {
    WheelAction::ALL.iter().position(|&x| x == a).unwrap_or(0) as i32
}

fn wheel_at(i: i32) -> WheelAction {
    usize::try_from(i).ok().and_then(|i| WheelAction::ALL.get(i).copied()).unwrap_or_default()
}

impl Ui {
    /// Tools → Settings… (Ctrl+,).
    pub(super) fn open_settings(&mut self) {
        let Some(w) = self.window() else { return };
        self.settings_page.commands = Command::all();
        self.settings_page.capturing = None;
        self.refresh_settings_page();
        w.set_set_shortcut_row(-1);
        w.set_set_keyboard_note("".into());
        w.set_set_capturing(false);
        self.settings_page.open = true;
        w.set_settings_open(true);
    }

    pub(super) fn close_settings(&mut self) {
        self.settings_page.open = false;
        self.settings_page.capturing = None;
        if let Some(w) = self.window() {
            w.set_set_capturing(false);
            w.set_settings_open(false);
        }
    }

    /// Puts every value on the page (opening it, or after something changed elsewhere).
    pub(super) fn refresh_settings_page(&mut self) {
        let Some(w) = self.window() else { return };
        let s = self.settings.clone();
        w.set_set_watch_folder(s.enable_file_watcher);
        w.set_set_jump_to_newest(s.jump_to_newest_file);
        let editor = std::path::Path::new(&s.editor_path);
        w.set_set_editor_name(if s.editor_path.is_empty() {
            "".into()
        } else {
            display_name(editor).into()
        });
        w.set_set_settings_folder(
            rgview_core::settings::SettingsStore::default_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        w.set_set_open_at(i32::from(s.zoom_mode == ZoomMode::ActualSize));
        w.set_set_free_pan(s.enable_free_pan);
        w.set_set_hundred_percent(i32::from(s.actual_size_follows_scaling));
        w.set_set_sharp_from(
            PixelSharpFrom::ALL.iter().position(|&p| p == s.pixel_sharp_from).unwrap_or(1) as i32,
        );
        w.set_set_colour_management(s.colour_management);
        w.set_set_transparency(match s.checkerboard_mode {
            CheckerboardMode::None => 0,
            CheckerboardMode::Client => 1,
            CheckerboardMode::Image => 2,
        });
        w.set_set_background(match s.background {
            Background::Theme => 0,
            Background::Black => 1,
            Background::Grey => 2,
            Background::White => 3,
        });
        w.set_set_slideshow_seconds(i32::from(s.slideshow_interval));
        w.set_set_slideshow_countdown(s.slideshow_countdown);
        self.fill_mouse_choices();
        let names: Vec<SharedString> =
            WheelAction::ALL.iter().map(|&a| wheel_name(a).into()).collect();
        w.set_set_wheel_choices(ModelRc::new(VecModel::from(names)));
        let a = s.wheel_actions;
        w.set_set_wheel(wheel_index(a.wheel));
        w.set_set_ctrl_wheel(wheel_index(a.ctrl_wheel));
        w.set_set_shift_wheel(wheel_index(a.shift_wheel));
        w.set_set_alt_wheel(wheel_index(a.alt_wheel));
        w.set_set_sideways(wheel_index(a.sideways));
        w.set_set_theme(match s.theme {
            Theme::System => 0,
            Theme::Light => 1,
            Theme::Dark => 2,
        });
        w.set_set_show_gallery(s.show_gallery);
        w.set_set_renderer(match s.renderer {
            RendererChoice::Auto => 0,
            RendererChoice::OpenGl => 1,
            RendererChoice::Gpu => 2,
            RendererChoice::Software => 3,
        });
        self.fill_shortcut_rows();
    }

    fn fill_shortcut_rows(&self) {
        let Some(w) = self.window() else { return };
        let effective = shortcuts::effective(&self.settings.shortcuts);
        let rows: Vec<ModelRc<StandardListViewItem>> = self
            .settings_page
            .commands
            .iter()
            .map(|c| {
                let keys = effective.get(c).map(|k| keys::display(k)).unwrap_or_default();
                let cells: Vec<StandardListViewItem> =
                    vec![c.to_string().as_str().into(), keys.as_str().into()];
                ModelRc::new(VecModel::from(cells))
            })
            .collect();
        w.set_set_shortcut_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// One setting changed on the page: apply it now and save.
    pub(super) fn settings_changed(&mut self, what: &str) {
        let Some(w) = self.window() else { return };
        use Command::*;
        match what {
            "watch-folder" if w.get_set_watch_folder() != self.settings.enable_file_watcher => {
                self.toggle_file_watcher();
            }
            "jump-to-newest" if w.get_set_jump_to_newest() != self.settings.jump_to_newest_file => {
                self.toggle_jump_to_newest();
            }
            "open-at" => {
                let mode =
                    if w.get_set_open_at() == 1 { ZoomMode::ActualSize } else { ZoomMode::Fit };
                self.execute(SetZoomMode(mode));
            }
            "free-pan" if w.get_set_free_pan() != self.settings.enable_free_pan => {
                self.toggle_free_pan();
            }
            "hundred-percent" | "sharp-from" => {
                self.settings.actual_size_follows_scaling = w.get_set_hundred_percent() == 1;
                self.settings.pixel_sharp_from = usize::try_from(w.get_set_sharp_from())
                    .ok()
                    .and_then(|i| PixelSharpFrom::ALL.get(i).copied())
                    .unwrap_or_default();
                self.viewer.set_zoom_meaning(
                    self.settings.actual_size_follows_scaling,
                    self.settings.pixel_sharp_from.zoom(),
                );
                self.save_settings();
            }
            "colour-management"
                if w.get_set_colour_management() != self.settings.colour_management =>
            {
                self.execute(ToggleColorManagement);
            }
            "transparency" => {
                let mode = match w.get_set_transparency() {
                    0 => CheckerboardMode::None,
                    1 => CheckerboardMode::Client,
                    _ => CheckerboardMode::Image,
                };
                self.execute(SetCheckerboard(mode));
            }
            "background" => {
                let b = match w.get_set_background() {
                    1 => Background::Black,
                    2 => Background::Grey,
                    3 => Background::White,
                    _ => Background::Theme,
                };
                self.execute(SetBackgroundColor(b));
            }
            "slideshow" => {
                let range = rgview_core::settings::SLIDESHOW_INTERVAL;
                let seconds = w
                    .get_set_slideshow_seconds()
                    .clamp(i32::from(*range.start()), i32::from(*range.end()));
                self.settings.slideshow_interval = seconds as u8;
                self.settings.slideshow_countdown = w.get_set_slideshow_countdown();
                self.save_settings();
                self.update_countdown();
            }
            "mouse" => self.store_mouse_choices(),
            "wheel" => {
                self.settings.wheel_actions = WheelActions {
                    wheel: wheel_at(w.get_set_wheel()),
                    ctrl_wheel: wheel_at(w.get_set_ctrl_wheel()),
                    shift_wheel: wheel_at(w.get_set_shift_wheel()),
                    alt_wheel: wheel_at(w.get_set_alt_wheel()),
                    sideways: wheel_at(w.get_set_sideways()),
                };
                self.save_settings();
            }
            "theme" => {
                let theme = match w.get_set_theme() {
                    1 => Theme::Light,
                    2 => Theme::Dark,
                    _ => Theme::System,
                };
                self.execute(SetTheme(theme));
            }
            "show-gallery" if w.get_set_show_gallery() != self.settings.show_gallery => {
                self.execute(ToggleGallery);
            }
            "renderer" => {
                self.settings.renderer = match w.get_set_renderer() {
                    1 => RendererChoice::OpenGl,
                    2 => RendererChoice::Gpu,
                    3 => RendererChoice::Software,
                    _ => RendererChoice::Auto,
                };
                self.save_settings();
                self.set_status(&text!(invoke_renderer_next_start));
            }
            _ => {}
        }
    }

    /// A button on the page.
    pub(super) fn settings_action(&mut self, name: &str) {
        let Some(w) = self.window() else { return };
        match name {
            "close" => self.close_settings(),
            "choose-editor" => self.choose_editor(false),
            "open-folder" => open_settings_folder(),
            "set-default-viewer" => self.make_default_viewer(),
            "set-shortcut" => {
                let row = usize::try_from(w.get_set_shortcut_row()).ok();
                if let Some(&command) = row.and_then(|r| self.settings_page.commands.get(r)) {
                    self.settings_page.capturing = Some(command);
                    w.set_set_capturing(true);
                }
            }
            "cancel-capture" => {
                self.settings_page.capturing = None;
                w.set_set_capturing(false);
                w.set_set_keyboard_note(text!(invoke_shortcut_not_changed).into());
            }
            "clear-shortcut" => {
                let row = usize::try_from(w.get_set_shortcut_row()).ok();
                if let Some(&command) = row.and_then(|r| self.settings_page.commands.get(r)) {
                    let mut map = shortcuts::effective(&self.settings.shortcuts);
                    map.remove(&command);
                    self.apply_shortcuts(map);
                    w.set_set_keyboard_note(text!(invoke_no_shortcut, command.to_string()).into());
                }
            }
            "restore-shortcuts" => {
                self.apply_shortcuts(shortcuts::effective(&BTreeMap::new()));
                w.set_set_keyboard_note(text!(invoke_shortcuts_restored).into());
            }
            "restore-mouse" => {
                // PRO-MOUSE-05, and the wheel defaults with it.
                self.settings.mouse_click_actions = MouseClickActions::default();
                self.settings.confirm_mouse_delete = true;
                self.settings.wheel_actions = WheelActions::default();
                self.save_settings();
                self.refresh_settings_page();
                self.set_status(&text!(invoke_mouse_restored));
            }
            _ => log::warn!("unknown settings action {name}"),
        }
    }

    /// A key pressed while capturing a shortcut (spec 4.4).
    pub(super) fn shortcut_captured(&mut self, text: &str, mods: (bool, bool, bool, bool)) {
        let Some(command) = self.settings_page.capturing else { return };
        let (control, shift, alt, meta) = mods;
        // A modifier on its own: wait for the key.
        let Some(keys_text) = keys::from_press(text, control, alt, shift, meta) else { return };
        let Some(w) = self.window() else { return };
        self.settings_page.capturing = None;
        w.set_set_capturing(false);
        if RESERVED_KEYS.contains(&keys_text.as_str()) {
            w.set_set_keyboard_note(text!(invoke_reserved_keys).into());
            return;
        }
        if keys::to_keys(&keys_text).is_none() {
            w.set_set_keyboard_note(text!(invoke_key_not_usable).into());
            return;
        }
        let map = shortcuts::effective(&self.settings.shortcuts);
        match shortcuts::owner_of(&map, &keys_text) {
            Some(from) if from != command => {
                let shown = keys::display(&keys_text);
                self.settings_page.pending_move =
                    Some(MoveShortcut { to: command, keys: keys_text, from });
                self.dialog = Some(OpenDialog::MoveShortcut);
                self.show_dialog(
                    &text!(invoke_shortcut_in_use_title),
                    &text!(invoke_shortcut_in_use, shown, from.to_string(), command.to_string()),
                    &text!(invoke_move_button),
                    &text!(invoke_cancel),
                    false,
                );
            }
            _ => self.assign_shortcut(command, keys_text, None),
        }
    }

    /// The answer to "Move it?".
    pub(super) fn move_shortcut_answered(&mut self, confirmed: bool) {
        let Some(m) = self.settings_page.pending_move.take() else { return };
        if let Some(w) = self.window() {
            // Back to the page after the question (see `settings-refocus` in main.slint).
            w.set_settings_refocus(w.get_settings_refocus() + 1);
            if !confirmed {
                w.set_set_keyboard_note(text!(invoke_shortcut_not_changed).into());
                return;
            }
        }
        self.assign_shortcut(m.to, m.keys, Some(m.from));
    }

    fn assign_shortcut(
        &mut self,
        command: Command,
        keys_text: String,
        taken_from: Option<Command>,
    ) {
        let mut map = shortcuts::effective(&self.settings.shortcuts);
        if let Some(from) = taken_from {
            map.remove(&from);
        }
        let shown = keys::display(&keys_text);
        map.insert(command, keys_text);
        self.apply_shortcuts(map);
        if let Some(w) = self.window() {
            let note = match taken_from {
                Some(from) => {
                    text!(invoke_shortcut_moved, command.to_string(), shown, from.to_string())
                }
                None => text!(invoke_shortcut_set, command.to_string(), shown),
            };
            w.set_set_keyboard_note(note.into());
        }
    }

    /// Makes `map` every command's shortcut: saves the differences from the defaults, updates
    /// the menus and the list.
    fn apply_shortcuts(&mut self, map: BTreeMap<Command, String>) {
        self.settings.shortcuts = shortcuts::overrides_for(&map);
        self.save_settings();
        keys::install(&map);
        if let Some(w) = self.window() {
            w.set_shortcuts_version(w.get_shortcuts_version() + 1);
        }
        self.fill_shortcut_rows();
    }
}

/// Settings → General → Open Folder (CFG-06): the settings folder in the file manager.
fn open_settings_folder() {
    let Some(dir) = rgview_core::settings::SettingsStore::default_dir() else { return };
    std::thread::spawn(move || {
        let program = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if let Err(e) = std::fs::create_dir_all(&dir)
            .and_then(|()| std::process::Command::new(program).arg(&dir).spawn().map(|_| ()))
        {
            post(move |app| {
                app.notify(text!(
                    invoke_could_not_open_path,
                    dir.display().to_string(),
                    e.to_string()
                ));
            });
        }
    });
}
