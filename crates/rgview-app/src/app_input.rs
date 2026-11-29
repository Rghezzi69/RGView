// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 4 input and options: mouse click actions (spec 5.3), the right-click menu, the Mouse
//! Buttons box, Open in Editor, and the free panning and File Watcher switches.

use std::time::Instant;

use rgview_core::settings::{MouseButton, MouseClickActions};
use slint::{ModelRc, SharedString, VecModel};

use super::*;
use crate::mouse::{Button, Click, ClickTracker};

/// The commands offered in the Mouse Buttons box (PRO-MOUSE-01's "most useful commands"),
/// after "None". A binding to another command, set in `rgview.json`, is added to the list.
const MOUSE_COMMANDS: &[Command] = &[
    Command::ViewNext,
    Command::ViewPrevious,
    Command::ViewFirst,
    Command::ViewLast,
    Command::ToggleFullScreen,
    Command::ToggleSlideshow,
    Command::OpenContextMenu,
    Command::SetZoomForMouseClick,
    Command::ZoomIn,
    Command::ZoomOut,
    Command::SetZoomMode(ZoomMode::Fit),
    Command::SetZoomMode(ZoomMode::ActualSize),
    Command::OpenEditingApp,
    Command::Rotate(RotateDirection::Left),
    Command::Rotate(RotateDirection::Right),
    Command::CopyImage,
    Command::CopyImagePath,
    Command::SaveAs,
    Command::Delete,
    Command::ToggleAnimation,
    Command::ViewNextFrame,
    Command::ViewPreviousFrame,
    Command::ToggleGallery,
];

pub(super) struct InputState {
    clicks: ClickTracker,
    /// Where the mouse binding being run was clicked, for zooming and the context menu.
    click_at: Option<(f32, f32)>,
    /// Fires a pending left click once the double-click time has passed.
    click_timer: slint::Timer,
    /// The Mouse Buttons box's list: `None` first, then the commands.
    mouse_list: Vec<Option<Command>>,
    /// Open in Editor is waiting for the user to choose the editor.
    open_after_choosing: bool,
}

impl Default for InputState {
    fn default() -> Self {
        InputState {
            clicks: ClickTracker::new(rgview_platform::double_click_time()),
            click_at: None,
            click_timer: slint::Timer::default(),
            mouse_list: Vec::new(),
            open_after_choosing: false,
        }
    }
}

impl App {
    /// A mouse button went down or up on the image.
    pub(super) fn canvas_button(&mut self, button: i32, down: bool, x: f32, y: f32) {
        let Some(button) = Button::from_index(button) else { return };
        let input = &mut self.ui.input;
        if down {
            input.clicks.pressed(button, x, y);
            return;
        }
        // While Crop or the Colour Picker is open, the left button belongs to the tool.
        if button == Button::Left && self.ui.viewer.pointer_mode() != PointerMode::Pan {
            input.clicks.released(button, x, y, Instant::now(), false);
            return;
        }
        let bindings = &self.ui.settings.mouse_click_actions;
        let double_bound = bindings.command(MouseButton::LeftDoubleClick).is_some();
        match input.clicks.released(button, x, y, Instant::now(), double_bound) {
            Click::None => {}
            Click::Fire(b) => self.run_binding(b, x, y),
            Click::Pending => {
                let wait = input.clicks.double_click_time();
                input.click_timer.start(slint::TimerMode::SingleShot, wait, move || {
                    with_app(move |app| {
                        if let Click::Fire(b) = app.ui.input.clicks.pending_expired(Instant::now())
                        {
                            app.run_binding(b, x, y);
                        }
                    });
                });
            }
        }
    }

    /// The wheel turned over the image (spec 4.4): the action depends on the modifier held,
    /// and sideways scrolling has its own. Next/previous image goes through the dispatcher, so
    /// unsaved edits are asked about.
    pub(super) fn canvas_wheel(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        (control, shift, alt): (bool, bool, bool),
    ) {
        let a = self.ui.settings.wheel_actions;
        let (action, delta) = if dx.abs() > dy.abs() {
            (a.sideways, dx)
        } else if control {
            (a.ctrl_wheel, dy)
        } else if shift {
            (a.shift_wheel, dy)
        } else if alt {
            (a.alt_wheel, dy)
        } else {
            (a.wheel, dy)
        };
        if let Some(step) = self.ui.viewer.wheel(x, y, delta, action) {
            let command = if step > 0 { Command::ViewNext } else { Command::ViewPrevious };
            self.dispatch(command, Source::Mouse);
        }
    }

    /// The pointer moved with the left button down (for PRO-MOUSE-02's 4 px rule).
    pub(super) fn canvas_dragged(&mut self, x: f32, y: f32) {
        self.ui.input.clicks.moved(x, y);
        self.ui.viewer.pointer_dragged(x, y);
    }

    fn run_binding(&mut self, button: MouseButton, x: f32, y: f32) {
        let Some(command) = self.ui.settings.mouse_click_actions.command(button) else { return };
        log::debug!("mouse {button:?} runs {command}");
        self.ui.input.click_at = Some((x, y));
        self.dispatch(command, Source::Mouse);
        self.ui.input.click_at = None;
    }

    pub(super) fn mouse_buttons_answered(&mut self, confirmed: bool) {
        if self.ui.dialog != Some(OpenDialog::MouseButtons) {
            return;
        }
        self.ui.dialog = None;
        let Some(w) = self.ui.window() else { return };
        w.set_mouse_buttons_open(false);
        if !confirmed {
            return;
        }
        self.ui.store_mouse_choices();
        self.ui.set_status(&text!(invoke_mouse_saved));
    }

    /// PRO-MOUSE-05: puts the six defaults (and the Delete question) back in the box; OK
    /// keeps them.
    pub(super) fn mouse_buttons_restore(&mut self) {
        self.ui.show_mouse_choices(&MouseClickActions::default(), true);
    }
}

impl Ui {
    pub(super) fn click_position(&self) -> Option<(f32, f32)> {
        self.input.click_at
    }

    /// Opens the Mouse Buttons box with the current bindings.
    pub(super) fn open_mouse_buttons(&mut self) {
        let Some(w) = self.window() else { return };
        self.fill_mouse_choices();
        self.dialog = Some(OpenDialog::MouseButtons);
        w.set_mouse_buttons_open(true);
    }

    /// Saves the six drop-downs and the Delete question (Mouse Buttons box or Settings).
    pub(super) fn store_mouse_choices(&mut self) {
        let Some(w) = self.window() else { return };
        let list = &self.input.mouse_list;
        let pick = |i: i32| usize::try_from(i).ok().and_then(|i| list.get(i).copied()).flatten();
        let mut actions = self.settings.mouse_click_actions.clone();
        for (button, choice) in [
            (MouseButton::LeftClick, w.get_mouse_left()),
            (MouseButton::LeftDoubleClick, w.get_mouse_double()),
            (MouseButton::RightClick, w.get_mouse_right()),
            (MouseButton::WheelClick, w.get_mouse_wheel()),
            (MouseButton::XButton1, w.get_mouse_back()),
            (MouseButton::XButton2, w.get_mouse_forward()),
        ] {
            actions.set(button, pick(choice));
        }
        self.settings.mouse_click_actions = actions;
        self.settings.confirm_mouse_delete = w.get_mouse_confirm_delete();
        self.save_settings();
    }

    /// Fills the mouse drop-downs (list of commands and each button's choice) from the
    /// settings.
    pub(super) fn fill_mouse_choices(&mut self) {
        let Some(w) = self.window() else { return };
        let actions = self.settings.mouse_click_actions.clone();
        let mut list: Vec<Option<Command>> =
            std::iter::once(None).chain(MOUSE_COMMANDS.iter().copied().map(Some)).collect();
        for button in MouseButton::ALL {
            if let Some(c) = actions.command(button)
                && !list.contains(&Some(c))
            {
                list.push(Some(c));
            }
        }
        let names: Vec<SharedString> = list
            .iter()
            .map(|c| c.map_or_else(|| text!(invoke_none).into(), |c| c.to_string().into()))
            .collect();
        w.set_mouse_commands(ModelRc::new(VecModel::from(names)));
        self.input.mouse_list = list;
        self.show_mouse_choices(&actions, self.settings.confirm_mouse_delete);
    }

    pub(super) fn show_mouse_choices(&self, actions: &MouseClickActions, confirm_delete: bool) {
        let Some(w) = self.window() else { return };
        let index = |b: MouseButton| {
            let c = actions.command(b);
            self.input.mouse_list.iter().position(|x| *x == c).unwrap_or(0) as i32
        };
        w.set_mouse_left(index(MouseButton::LeftClick));
        w.set_mouse_double(index(MouseButton::LeftDoubleClick));
        w.set_mouse_right(index(MouseButton::RightClick));
        w.set_mouse_wheel(index(MouseButton::WheelClick));
        w.set_mouse_back(index(MouseButton::XButton1));
        w.set_mouse_forward(index(MouseButton::XButton2));
        w.set_mouse_confirm_delete(confirm_delete);
    }

    /// The right-click menu, at the click (or the middle of the image from the keyboard).
    pub(super) fn show_context_menu(&self) {
        let Some(w) = self.window() else { return };
        let (x, y) = self.click_position().unwrap_or_else(|| self.viewer.canvas_centre());
        w.invoke_show_context_menu(x, y);
    }

    pub(super) fn toggle_free_pan(&mut self) {
        let on = !self.settings.enable_free_pan;
        self.settings.enable_free_pan = on;
        self.viewer.set_free_pan(on);
        self.apply_settings();
        self.save_settings();
        self.set_status(&if on {
            text!(invoke_free_panning_on)
        } else {
            text!(invoke_free_panning_off)
        });
    }

    pub(super) fn toggle_file_watcher(&mut self) {
        let on = !self.settings.enable_file_watcher;
        self.settings.enable_file_watcher = on;
        self.viewer.set_watching(on);
        self.apply_settings();
        self.save_settings();
        self.set_status(&if on { text!(invoke_watching_on) } else { text!(invoke_watching_off) });
    }

    pub(super) fn toggle_jump_to_newest(&mut self) {
        let on = !self.settings.jump_to_newest_file;
        self.settings.jump_to_newest_file = on;
        self.viewer.set_jump_to_newest(on);
        self.apply_settings();
        self.save_settings();
        self.set_status(&if on { text!(invoke_jump_on) } else { text!(invoke_jump_off) });
    }

    /// Open in Editor: the first time, asks which program to use (the maintainer's decision,
    /// 2026-11-26).
    pub(super) fn open_in_editor(&mut self) {
        let Some(path) = self.viewer.shown_path() else { return };
        if self.settings.editor_path.is_empty() {
            self.choose_editor(true);
            return;
        }
        let editor = PathBuf::from(&self.settings.editor_path);
        if self.viewer.is_edited() {
            self.set_status(&text!(invoke_edits_not_in_file));
        }
        std::thread::Builder::new()
            .name("open-editor".into())
            .spawn(move || {
                let result = if editor.is_file() {
                    std::process::Command::new(&editor).arg(&path).spawn().map(|_| ())
                } else {
                    Err(std::io::Error::from(std::io::ErrorKind::NotFound))
                };
                post(move |app| match result {
                    Ok(()) => log::info!("opened {} in {}", path.display(), editor.display()),
                    Err(e) => {
                        let name = display_name(&editor);
                        app.notify(text!(invoke_editor_failed, name, e.to_string()));
                    }
                });
            })
            .expect("failed to start the editor");
    }

    /// Tools → Choose Editor…: the system Open dialog, for a program.
    pub(super) fn choose_editor(&mut self, then_open: bool) {
        let Some(w) = self.window() else { return };
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(text!(invoke_choose_editor_title))
            .set_parent(&w.window().window_handle());
        if cfg!(windows) {
            dialog = dialog.add_filter(text!(invoke_programs_filter), &["exe"]);
        }
        if let Some(dir) = PathBuf::from(&self.settings.editor_path).parent()
            && !dir.as_os_str().is_empty()
        {
            dialog = dialog.set_directory(dir);
        }
        self.input.open_after_choosing = then_open;
        let spawned = slint::spawn_local(async move {
            let picked = dialog.pick_file().await.map(|f| f.path().to_path_buf());
            with_app(move |app| {
                app.ui.system_dialog_open = false;
                let then_open = std::mem::take(&mut app.ui.input.open_after_choosing);
                let Some(editor) = picked else { return };
                app.ui.settings.editor_path = editor.display().to_string();
                app.ui.save_settings();
                if app.ui.settings_page.open {
                    app.ui.refresh_settings_page();
                }
                app.ui.set_status(&text!(invoke_editor_chosen, display_name(&editor)));
                if then_open {
                    app.ui.open_in_editor();
                }
            });
        });
        match spawned {
            Ok(_) => self.system_dialog_open = true,
            Err(e) => log::error!("could not show the Open dialog: {e}"),
        }
    }
}
