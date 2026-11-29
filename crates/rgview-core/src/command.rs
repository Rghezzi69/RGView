// SPDX-License-Identifier: GPL-3.0-or-later
//! Commands and the single dispatcher (spec 3.2, ARCH-02).
//!
//! Every user action is a [`Command`]. Menus, hotkeys, toolbar, mouse and tools all produce
//! commands and hand them to one [`Dispatcher`], which runs on the UI thread. Commands that
//! destroy data ask for confirmation inside the dispatcher, so no input path can skip it.
//!
//! Each command has a text form, `Name` or `Name:Argument` (for example `Rotate:Left`). This
//! is the ImageGlass `IG_` name without the prefix (spec 4.4), and is what the UI sends and
//! what key and mouse bindings will store.

use std::fmt;
use std::str::FromStr;

use crate::settings::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RotateDirection {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FlipAxis {
    Horizontal,
    Vertical,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ZoomMode {
    /// Fit to window.
    #[default]
    Fit,
    /// Actual size, 100%.
    ActualSize,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum SortBy {
    #[default]
    Name,
    DateTaken,
    DateModified,
    FileSize,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

/// Checkerboard behind transparent parts of an image (spec 4.3). Behind the image by default
/// (the maintainer's decision, 2026-11-25).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum CheckerboardMode {
    None,
    /// The whole image area of the window.
    Client,
    /// Only the area the image covers.
    #[default]
    Image,
}

/// The colour behind the image (spec 4.3).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum Background {
    /// The theme's own background.
    #[default]
    Theme,
    Black,
    Grey,
    White,
}

/// Actions inside an open tool panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ToolAction {
    /// Crop tool: crop to the selection.
    Crop,
    /// Crop tool: copy the selection to the clipboard.
    CopySelection,
    /// Crop tool: save the selection as a new file.
    SaveSelection,
    /// Resize tool: resize to the chosen size.
    Resize,
    /// Frames tool: save every frame or page as PNG files.
    ExportFrames,
    /// Close the tool panel.
    Close,
}

/// How the colour picker's colour is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorFormat {
    Hex,
    Rgb,
    Hsl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tool {
    CropImage,
    ImageResizer,
    ColorPicker,
    FrameNav,
}

/// One user action. Variants with an argument take exactly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Command {
    // File
    OpenFile,
    SaveAs,
    SaveAsPdf,
    Print,
    OpenEditingApp,
    SetDesktopBackground,
    Exit,
    // Edit
    CopyImage,
    CopyImagePath,
    PasteImage,
    Rotate(RotateDirection),
    Flip(FlipAxis),
    Delete,
    // View
    ZoomIn,
    ZoomOut,
    SetZoomMode(ZoomMode),
    /// Mouse: when fitted, 100% at the clicked point; otherwise Fit to window (the maintainer's decision,
    /// 2026-11-26).
    SetZoomForMouseClick,
    ToggleLockZoom,
    /// Pan to the limit on one side (PRO-PAN-06).
    PanToLeft,
    PanToRight,
    PanToTop,
    PanToBottom,
    /// Pan a tenth of the window, to see more of that side (the maintainer's decision, 2026-11-26).
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
    ToggleFreePan,
    OpenContextMenu,
    ToggleFullScreen,
    ToggleSlideshow,
    ToggleGallery,
    SetCheckerboard(CheckerboardMode),
    SetBackgroundColor(Background),
    SlideshowOptions,
    SetSortBy(SortBy),
    SetSortOrder(SortOrder),
    SetTheme(Theme),
    ToggleColorManagement,
    // Go
    ViewNext,
    ViewPrevious,
    ViewFirst,
    ViewLast,
    GoTo,
    ViewNextFolder,
    ViewPreviousFolder,
    ViewNextFrame,
    ViewPreviousFrame,
    ToggleAnimation,
    // Tools
    OpenTool(Tool),
    ToolAction(ToolAction),
    CopyColor(ColorFormat),
    ToggleFileWatcher,
    ToggleJumpToNewest,
    ChooseEditor,
    MouseButtons,
    OpenSettings,
    /// Register RGView for the eight file types and open Windows' Default apps (PLAT-03).
    SetDefaultViewer,
    // Help
    CheckForUpdates,
    About,
}

/// Where a command came from. Logged, and used by tests to check every path behaves the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    Menu,
    Toolbar,
    Hotkey,
    Mouse,
    Tool,
    Dialog,
}

/// A question the dispatcher needs answered before running a destructive command. The app
/// puts it into words (NFR-I18N-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmation {
    /// Move the image to the Recycle Bin.
    Delete,
    /// Replacing an existing file with a save that did not go through a system Save dialog,
    /// which would have asked already (ARCH-02).
    Overwrite { file_name: String },
    /// Leaving an image with unsaved edits (the maintainer's decision, 2026-11-25).
    Discard { file_name: String },
}

impl Confirmation {
    pub fn overwrite(file_name: &str) -> Confirmation {
        Confirmation::Overwrite { file_name: file_name.to_owned() }
    }

    pub fn discard(file_name: &str) -> Confirmation {
        Confirmation::Discard { file_name: file_name.to_owned() }
    }
}

impl Command {
    /// The confirmation needed before this command runs, if it destroys data (ARCH-02).
    /// Overwriting on save is confirmed through [`Dispatcher::confirm_overwrite`].
    pub fn confirmation(&self) -> Option<Confirmation> {
        match self {
            Command::Delete => Some(Confirmation::Delete),
            _ => None,
        }
    }

    /// Every command, one of each argument value. Used by tests and the bindings lists.
    pub fn all() -> Vec<Command> {
        use Command::*;
        vec![
            OpenFile,
            SaveAs,
            SaveAsPdf,
            Print,
            OpenEditingApp,
            SetDesktopBackground,
            Exit,
            CopyImage,
            CopyImagePath,
            PasteImage,
            Rotate(RotateDirection::Left),
            Rotate(RotateDirection::Right),
            Flip(FlipAxis::Horizontal),
            Flip(FlipAxis::Vertical),
            Delete,
            ZoomIn,
            ZoomOut,
            SetZoomMode(ZoomMode::Fit),
            SetZoomMode(ZoomMode::ActualSize),
            SetZoomForMouseClick,
            ToggleLockZoom,
            PanToLeft,
            PanToRight,
            PanToTop,
            PanToBottom,
            PanLeft,
            PanRight,
            PanUp,
            PanDown,
            ToggleFreePan,
            OpenContextMenu,
            ToggleFullScreen,
            ToggleSlideshow,
            ToggleGallery,
            SetCheckerboard(CheckerboardMode::None),
            SetCheckerboard(CheckerboardMode::Client),
            SetCheckerboard(CheckerboardMode::Image),
            SetBackgroundColor(Background::Theme),
            SetBackgroundColor(Background::Black),
            SetBackgroundColor(Background::Grey),
            SetBackgroundColor(Background::White),
            SlideshowOptions,
            SetSortBy(SortBy::Name),
            SetSortBy(SortBy::DateTaken),
            SetSortBy(SortBy::DateModified),
            SetSortBy(SortBy::FileSize),
            SetSortOrder(SortOrder::Ascending),
            SetSortOrder(SortOrder::Descending),
            SetTheme(Theme::System),
            SetTheme(Theme::Light),
            SetTheme(Theme::Dark),
            ToggleColorManagement,
            ViewNext,
            ViewPrevious,
            ViewFirst,
            ViewLast,
            GoTo,
            ViewNextFolder,
            ViewPreviousFolder,
            ViewNextFrame,
            ViewPreviousFrame,
            ToggleAnimation,
            OpenTool(Tool::CropImage),
            OpenTool(Tool::ImageResizer),
            OpenTool(Tool::ColorPicker),
            OpenTool(Tool::FrameNav),
            ToolAction(self::ToolAction::Crop),
            ToolAction(self::ToolAction::CopySelection),
            ToolAction(self::ToolAction::SaveSelection),
            ToolAction(self::ToolAction::Resize),
            ToolAction(self::ToolAction::ExportFrames),
            ToolAction(self::ToolAction::Close),
            CopyColor(ColorFormat::Hex),
            CopyColor(ColorFormat::Rgb),
            CopyColor(ColorFormat::Hsl),
            ToggleFileWatcher,
            ToggleJumpToNewest,
            ChooseEditor,
            MouseButtons,
            OpenSettings,
            SetDefaultViewer,
            CheckForUpdates,
            About,
        ]
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use Command::*;
        match self {
            Rotate(d) => write!(f, "Rotate:{d:?}"),
            Flip(a) => write!(f, "Flip:{a:?}"),
            SetZoomMode(m) => write!(f, "SetZoomMode:{m:?}"),
            SetCheckerboard(m) => write!(f, "SetCheckerboard:{m:?}"),
            SetSortBy(s) => write!(f, "SetSortBy:{s:?}"),
            SetSortOrder(o) => write!(f, "SetSortOrder:{o:?}"),
            SetTheme(t) => write!(f, "SetTheme:{t:?}"),
            OpenTool(t) => write!(f, "OpenTool:{t:?}"),
            SetBackgroundColor(b) => write!(f, "SetBackgroundColor:{b:?}"),
            ToolAction(a) => write!(f, "ToolAction:{a:?}"),
            CopyColor(c) => write!(f, "CopyColor:{c:?}"),
            other => write!(f, "{other:?}"),
        }
    }
}

/// The text was not a known command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCommand(pub String);

impl fmt::Display for UnknownCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown command {:?}", self.0)
    }
}

impl std::error::Error for UnknownCommand {}

impl FromStr for Command {
    type Err = UnknownCommand;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Command::all()
            .into_iter()
            .find(|c| c.to_string() == s)
            .ok_or_else(|| UnknownCommand(s.to_owned()))
    }
}

/// What the dispatcher drives. The app implements this on top of its window.
pub trait Handler {
    /// Whether the command can run now. When it cannot, the handler tells the user why.
    fn check_available(&mut self, command: Command) -> bool;
    /// Shows a confirmation; the answer must come back through
    /// [`Dispatcher::answer_confirmation`].
    fn ask_confirmation(&mut self, confirmation: &Confirmation);
    /// The confirmation needed before `command` runs, if any. By default the command's own
    /// (Delete); the app adds "discard changes" for commands that leave an edited image, and
    /// lets a mouse button's Delete skip the question when the user turned it off
    /// (PRO-MOUSE-04).
    fn confirmation_for(&mut self, command: Command, source: Source) -> Option<Confirmation> {
        let _ = source;
        command.confirmation()
    }
    /// Runs a command that is available and, if needed, confirmed.
    fn execute(&mut self, command: Command);
    /// The answer to [`Dispatcher::confirm_overwrite`].
    fn overwrite_answered(&mut self, confirmed: bool);
    /// The answer to [`Dispatcher::confirm_discard`].
    fn discard_answered(&mut self, confirmed: bool);
}

/// What an open confirmation is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Pending {
    Command(Command),
    Overwrite,
    Discard,
}

/// The single place every command goes through.
#[derive(Debug, Default)]
pub struct Dispatcher {
    pending: Option<Pending>,
}

impl Dispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dispatch(&mut self, handler: &mut impl Handler, command: Command, source: Source) {
        log::debug!("command {command} from {source:?}");
        if self.pending.is_some() {
            log::debug!("ignored {command}: a confirmation is open");
            return;
        }
        if !handler.check_available(command) {
            return;
        }
        match handler.confirmation_for(command, source) {
            Some(question) => {
                self.pending = Some(Pending::Command(command));
                handler.ask_confirmation(&question);
            }
            None => handler.execute(command),
        }
    }

    /// Asks before a save replaces `file_name` (ARCH-02). The answer goes to
    /// [`Handler::overwrite_answered`]. Returns false (and asks nothing) if another
    /// confirmation is already open.
    pub fn confirm_overwrite(&mut self, handler: &mut impl Handler, file_name: &str) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(Pending::Overwrite);
        handler.ask_confirmation(&Confirmation::overwrite(file_name));
        true
    }

    /// Asks before an action that is not a command (a gallery click, a dropped file, closing
    /// the window) leaves an image with unsaved edits. The answer goes to
    /// [`Handler::discard_answered`]. Returns false (and asks nothing) if another confirmation
    /// is already open.
    pub fn confirm_discard(&mut self, handler: &mut impl Handler, file_name: &str) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(Pending::Discard);
        handler.ask_confirmation(&Confirmation::discard(file_name));
        true
    }

    /// The user answered the open confirmation.
    pub fn answer_confirmation(&mut self, handler: &mut impl Handler, confirmed: bool) {
        let answer = if confirmed { "yes" } else { "no" };
        match self.pending.take() {
            Some(Pending::Command(command)) => {
                log::debug!("confirmation for {command}: {answer}");
                if confirmed {
                    handler.execute(command);
                }
            }
            Some(Pending::Overwrite) => {
                log::debug!("confirmation to replace a file: {answer}");
                handler.overwrite_answered(confirmed);
            }
            Some(Pending::Discard) => {
                log::debug!("confirmation to discard changes: {answer}");
                handler.discard_answered(confirmed);
            }
            None => {}
        }
    }

    pub fn is_confirming(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        unavailable: Vec<Command>,
        asked: Vec<Confirmation>,
        executed: Vec<Command>,
        overwrite: Vec<bool>,
        discard: Vec<bool>,
    }

    impl Handler for Recorder {
        fn check_available(&mut self, command: Command) -> bool {
            !self.unavailable.contains(&command)
        }
        fn ask_confirmation(&mut self, c: &Confirmation) {
            self.asked.push(c.clone());
        }
        fn execute(&mut self, command: Command) {
            self.executed.push(command);
        }
        fn overwrite_answered(&mut self, confirmed: bool) {
            self.overwrite.push(confirmed);
        }
        fn discard_answered(&mut self, confirmed: bool) {
            self.discard.push(confirmed);
        }
    }

    /// A handler with unsaved edits: ViewNext asks first.
    struct Edited(Recorder);

    impl Handler for Edited {
        fn check_available(&mut self, c: Command) -> bool {
            self.0.check_available(c)
        }
        fn confirmation_for(&mut self, c: Command, _source: Source) -> Option<Confirmation> {
            if c == Command::ViewNext {
                Some(Confirmation::discard("a.jpg"))
            } else {
                c.confirmation()
            }
        }
        fn ask_confirmation(&mut self, c: &Confirmation) {
            self.0.ask_confirmation(c);
        }
        fn execute(&mut self, c: Command) {
            self.0.execute(c);
        }
        fn overwrite_answered(&mut self, confirmed: bool) {
            self.0.overwrite_answered(confirmed);
        }
        fn discard_answered(&mut self, confirmed: bool) {
            self.0.discard_answered(confirmed);
        }
    }

    #[test]
    fn leaving_an_edited_image_asks_from_every_input_path() {
        for source in [Source::Menu, Source::Toolbar, Source::Hotkey, Source::Mouse] {
            let mut h = Edited(Recorder::default());
            let mut d = Dispatcher::new();
            d.dispatch(&mut h, Command::ViewNext, source);
            assert!(h.0.executed.is_empty(), "{source:?} left without asking");
            assert!(matches!(h.0.asked[0], Confirmation::Discard { .. }));
            d.answer_confirmation(&mut h, true);
            assert_eq!(h.0.executed, vec![Command::ViewNext]);
        }
    }

    #[test]
    fn discard_for_non_commands_is_answered_through_the_handler() {
        let mut h = Recorder::default();
        let mut d = Dispatcher::new();
        assert!(d.confirm_discard(&mut h, "a.jpg"));
        assert!(!d.confirm_discard(&mut h, "a.jpg"));
        d.answer_confirmation(&mut h, true);
        assert_eq!(h.discard, vec![true]);
    }

    #[test]
    fn overwrite_is_confirmed_in_the_dispatcher() {
        let mut h = Recorder::default();
        let mut d = Dispatcher::new();
        assert!(d.confirm_overwrite(&mut h, "photo.png"));
        assert_eq!(h.asked[0], Confirmation::overwrite("photo.png"));
        // Nothing else runs while the question is open, and no second question is stacked.
        d.dispatch(&mut h, Command::ViewNext, Source::Hotkey);
        assert!(!d.confirm_overwrite(&mut h, "other.png"));
        d.answer_confirmation(&mut h, false);
        assert_eq!(h.overwrite, vec![false]);
        assert!(h.executed.is_empty());
    }

    #[test]
    fn frame_commands_have_their_text_forms() {
        assert_eq!("ViewNextFrame".parse::<Command>(), Ok(Command::ViewNextFrame));
        assert_eq!("ToggleAnimation".parse::<Command>(), Ok(Command::ToggleAnimation));
        assert_eq!("ToggleColorManagement".parse::<Command>(), Ok(Command::ToggleColorManagement));
    }

    #[test]
    fn text_form_round_trips_for_every_command() {
        for c in Command::all() {
            let text = c.to_string();
            assert_eq!(text.parse::<Command>(), Ok(c), "{text}");
        }
    }

    #[test]
    fn text_forms_are_unique() {
        let mut names: Vec<String> = Command::all().iter().map(|c| c.to_string()).collect();
        let total = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), total);
    }

    #[test]
    fn text_form_examples() {
        assert_eq!(Command::ViewNext.to_string(), "ViewNext");
        assert_eq!(Command::Rotate(RotateDirection::Left).to_string(), "Rotate:Left");
        assert_eq!(Command::SetTheme(Theme::Dark).to_string(), "SetTheme:Dark");
        assert!("IG_ViewNext".parse::<Command>().is_err());
        assert!("Rotate:Up".parse::<Command>().is_err());
    }

    #[test]
    fn plain_commands_run_straight_away() {
        let mut h = Recorder::default();
        let mut d = Dispatcher::new();
        d.dispatch(&mut h, Command::ToggleGallery, Source::Menu);
        assert_eq!(h.executed, vec![Command::ToggleGallery]);
        assert!(h.asked.is_empty());
    }

    #[test]
    fn unavailable_commands_do_not_run_or_ask() {
        let mut h = Recorder { unavailable: vec![Command::Delete], ..Default::default() };
        let mut d = Dispatcher::new();
        d.dispatch(&mut h, Command::Delete, Source::Hotkey);
        assert!(h.executed.is_empty());
        assert!(h.asked.is_empty());
    }

    #[test]
    fn delete_asks_first_from_every_input_path() {
        for source in [Source::Menu, Source::Toolbar, Source::Hotkey, Source::Mouse, Source::Tool] {
            let mut h = Recorder::default();
            let mut d = Dispatcher::new();
            d.dispatch(&mut h, Command::Delete, source);
            assert!(h.executed.is_empty(), "{source:?} ran Delete without asking");
            assert_eq!(h.asked.len(), 1);

            d.answer_confirmation(&mut h, true);
            assert_eq!(h.executed, vec![Command::Delete]);
        }
    }

    #[test]
    fn answering_no_cancels() {
        let mut h = Recorder::default();
        let mut d = Dispatcher::new();
        d.dispatch(&mut h, Command::Delete, Source::Menu);
        d.answer_confirmation(&mut h, false);
        assert!(h.executed.is_empty());
        assert!(!d.is_confirming());
        // A stray second answer does nothing.
        d.answer_confirmation(&mut h, true);
        assert!(h.executed.is_empty());
    }

    #[test]
    fn other_commands_wait_while_a_confirmation_is_open() {
        let mut h = Recorder::default();
        let mut d = Dispatcher::new();
        d.dispatch(&mut h, Command::Delete, Source::Menu);
        d.dispatch(&mut h, Command::ViewNext, Source::Hotkey);
        assert!(h.executed.is_empty());
    }
}
