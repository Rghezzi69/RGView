// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings service (spec section 7): one per-user `rgview.json`.
//!
//! - CFG-01: effective settings are the built-in defaults overridden by the file.
//! - CFG-02 / NFR-REL-01: only non-default keys are saved; writes are atomic.
//! - CFG-03: a file that cannot be parsed, or holds a wrong value type, is renamed
//!   `rgview.json.bad` and the app starts with defaults.
//! - CFG-04: `//` comments and trailing commas are accepted.
//! - CFG-05: an older settings format is reported so the app can ask before resetting.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::command::{Background, CheckerboardMode, Command, SortBy, SortOrder, ZoomMode};
use crate::jsonc;

/// Name of the settings file inside the settings folder.
pub const SETTINGS_FILE: &str = "rgview.json";
/// Name a broken settings file is renamed to (CFG-03).
pub const BAD_SETTINGS_FILE: &str = "rgview.json.bad";
/// Current settings format. Bump only when an older file can no longer be read as-is.
pub const CURRENT_CONFIG_VERSION: u32 = 1;

const VERSION_KEY: &str = "ConfigVersion";

/// Light, dark, or follow the operating system (spec 4.4).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// Renderer override (RUST-02). `Auto` follows the platform's order (OpenGL first on Windows,
/// GPU first elsewhere) with automatic fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RendererChoice {
    #[default]
    Auto,
    #[serde(rename = "GPU")]
    Gpu,
    #[serde(rename = "OpenGL")]
    OpenGl,
    Software,
}

/// All user settings. Missing keys take their default value (CFG-01).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub config_version: u32,
    pub theme: Theme,
    pub renderer: RendererChoice,
    pub show_gallery: bool,
    /// How a newly shown image is zoomed: fit to window or actual size (spec 4.2).
    pub zoom_mode: ZoomMode,
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    /// Convert images to the display's colour profile (spec 4.2; the maintainer's decision, 2026-11-25).
    pub colour_management: bool,
    /// Save options, remembered from the last save (FMT-02).
    pub jpeg_quality: u8,
    pub webp_lossless: bool,
    pub webp_quality: u8,
    pub tiff_compression: TiffCompression,
    /// Checkerboard behind transparent parts (spec 4.3).
    pub checkerboard_mode: CheckerboardMode,
    /// The colour behind the image.
    pub background: Background,
    /// Seconds each image stays on screen in a slideshow, 1–60 (spec 4.2).
    pub slideshow_interval: u8,
    /// Show the seconds left before the next slide.
    pub slideshow_countdown: bool,
    /// Free panning (section 5.1).
    pub enable_free_pan: bool,
    /// Watch the folder for changes (section 5.2, PRO-FW-01).
    pub enable_file_watcher: bool,
    /// Show a newly created file as soon as it is ready (PRO-FW-05).
    pub jump_to_newest_file: bool,
    /// The command each mouse button runs (section 5.3).
    pub mouse_click_actions: MouseClickActions,
    /// Ask before a mouse button deletes an image (PRO-MOUSE-04).
    pub confirm_mouse_delete: bool,
    /// The program Open in Editor starts; empty until the user chooses one.
    pub editor_path: String,
    /// 100% follows the display scaling instead of one photo pixel per screen pixel
    /// (NFR-DPI-01; off by default).
    pub actual_size_follows_scaling: bool,
    /// From which zoom scaling turns pixel-sharp (spec 4.2).
    pub pixel_sharp_from: PixelSharpFrom,
    /// What the mouse wheel does, with and without modifier keys (spec 4.4).
    pub wheel_actions: WheelActions,
    /// The user's changes to the built-in shortcuts: command text form → keys, "" for none
    /// (see `shortcuts.rs`).
    pub shortcuts: std::collections::BTreeMap<String, String>,
}

/// From which zoom (in the 100% meaning chosen) the picture is drawn with sharp pixels rather
/// than smoothed (spec 4.2; the maintainer's decision, 2026-11-26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PixelSharpFrom {
    #[serde(rename = "100%")]
    Percent100,
    #[default]
    #[serde(rename = "200%")]
    Percent200,
    #[serde(rename = "400%")]
    Percent400,
    Never,
}

impl PixelSharpFrom {
    pub const ALL: [PixelSharpFrom; 4] = [
        PixelSharpFrom::Percent100,
        PixelSharpFrom::Percent200,
        PixelSharpFrom::Percent400,
        PixelSharpFrom::Never,
    ];

    /// The zoom (1.0 = 100%) from which pixels are sharp; `None` for never.
    pub fn zoom(self) -> Option<f64> {
        match self {
            PixelSharpFrom::Percent100 => Some(1.0),
            PixelSharpFrom::Percent200 => Some(2.0),
            PixelSharpFrom::Percent400 => Some(4.0),
            PixelSharpFrom::Never => None,
        }
    }
}

/// What a turn of the wheel does (spec 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WheelAction {
    #[default]
    Zoom,
    /// Next image when turned down (or right), previous when turned up (or left).
    NextPrevious,
    PanUpDown,
    PanLeftRight,
    None,
}

impl WheelAction {
    pub const ALL: [WheelAction; 5] = [
        WheelAction::Zoom,
        WheelAction::NextPrevious,
        WheelAction::PanUpDown,
        WheelAction::PanLeftRight,
        WheelAction::None,
    ];
}

/// The wheel with each modifier, and sideways scrolling (the maintainer's decisions, 2026-11-26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WheelActions {
    pub wheel: WheelAction,
    pub ctrl_wheel: WheelAction,
    pub shift_wheel: WheelAction,
    pub alt_wheel: WheelAction,
    /// Touchpad sideways swipes and tilt wheels.
    pub sideways: WheelAction,
}

impl Default for WheelActions {
    fn default() -> Self {
        WheelActions {
            wheel: WheelAction::Zoom,
            ctrl_wheel: WheelAction::Zoom,
            shift_wheel: WheelAction::PanLeftRight,
            alt_wheel: WheelAction::NextPrevious,
            sideways: WheelAction::PanLeftRight,
        }
    }
}

/// The six mouse buttons RGView binds (section 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    LeftClick,
    LeftDoubleClick,
    RightClick,
    WheelClick,
    /// Back.
    XButton1,
    /// Forward.
    XButton2,
}

impl MouseButton {
    pub const ALL: [MouseButton; 6] = [
        MouseButton::LeftClick,
        MouseButton::LeftDoubleClick,
        MouseButton::RightClick,
        MouseButton::WheelClick,
        MouseButton::XButton1,
        MouseButton::XButton2,
    ];
}

/// Text that means "no command" in a mouse binding.
pub const NO_COMMAND: &str = "None";

/// Mouse button bindings: each is a command's text form (`"ViewNext"`, `"Rotate:Left"`) or
/// `"None"`. Missing buttons take their defaults; an unknown command is treated as `"None"`
/// with a note in the log, rather than failing the whole settings file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MouseClickActions {
    pub left_click: String,
    pub left_double_click: String,
    pub right_click: String,
    pub wheel_click: String,
    #[serde(rename = "XButton1")]
    pub x_button1: String,
    #[serde(rename = "XButton2")]
    pub x_button2: String,
}

impl Default for MouseClickActions {
    /// Section 5.3's defaults.
    fn default() -> Self {
        MouseClickActions {
            left_click: NO_COMMAND.into(),
            left_double_click: Command::ToggleFullScreen.to_string(),
            right_click: Command::OpenContextMenu.to_string(),
            wheel_click: Command::SetZoomForMouseClick.to_string(),
            x_button1: Command::ViewPrevious.to_string(),
            x_button2: Command::ViewNext.to_string(),
        }
    }
}

impl MouseClickActions {
    fn slot(&mut self, button: MouseButton) -> &mut String {
        match button {
            MouseButton::LeftClick => &mut self.left_click,
            MouseButton::LeftDoubleClick => &mut self.left_double_click,
            MouseButton::RightClick => &mut self.right_click,
            MouseButton::WheelClick => &mut self.wheel_click,
            MouseButton::XButton1 => &mut self.x_button1,
            MouseButton::XButton2 => &mut self.x_button2,
        }
    }

    fn text(&self, button: MouseButton) -> &str {
        match button {
            MouseButton::LeftClick => &self.left_click,
            MouseButton::LeftDoubleClick => &self.left_double_click,
            MouseButton::RightClick => &self.right_click,
            MouseButton::WheelClick => &self.wheel_click,
            MouseButton::XButton1 => &self.x_button1,
            MouseButton::XButton2 => &self.x_button2,
        }
    }

    /// The command bound to `button`, or `None` if nothing is (or the text is not a command).
    pub fn command(&self, button: MouseButton) -> Option<Command> {
        let text = self.text(button);
        if text == NO_COMMAND || text.is_empty() {
            return None;
        }
        match text.parse() {
            Ok(command) => Some(command),
            Err(e) => {
                log::warn!("mouse binding for {button:?}: {e}");
                None
            }
        }
    }

    /// Binds `button` to `command` (`None` unbinds it).
    pub fn set(&mut self, button: MouseButton, command: Option<Command>) {
        *self.slot(button) = command.map_or_else(|| NO_COMMAND.into(), |c| c.to_string());
    }
}

/// Slideshow interval limits in seconds (spec 4.2).
pub const SLIDESHOW_INTERVAL: std::ops::RangeInclusive<u8> = 1..=60;

/// TIFF compression for saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TiffCompression {
    #[default]
    #[serde(rename = "LZW")]
    Lzw,
    #[serde(rename = "ZIP")]
    Zip,
    None,
}

impl From<TiffCompression> for rgview_codecs::TiffCompression {
    fn from(c: TiffCompression) -> Self {
        match c {
            TiffCompression::Lzw => rgview_codecs::TiffCompression::Lzw,
            TiffCompression::Zip => rgview_codecs::TiffCompression::Zip,
            TiffCompression::None => rgview_codecs::TiffCompression::None,
        }
    }
}

impl From<rgview_codecs::TiffCompression> for TiffCompression {
    fn from(c: rgview_codecs::TiffCompression) -> Self {
        match c {
            rgview_codecs::TiffCompression::Lzw => TiffCompression::Lzw,
            rgview_codecs::TiffCompression::Zip => TiffCompression::Zip,
            rgview_codecs::TiffCompression::None => TiffCompression::None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            theme: Theme::System,
            renderer: RendererChoice::Auto,
            show_gallery: true,
            zoom_mode: ZoomMode::Fit,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Ascending,
            colour_management: true,
            jpeg_quality: 90,
            webp_lossless: false,
            webp_quality: 90,
            tiff_compression: TiffCompression::Lzw,
            checkerboard_mode: CheckerboardMode::Image,
            background: Background::Theme,
            slideshow_interval: 5,
            slideshow_countdown: false,
            enable_free_pan: true,
            enable_file_watcher: true,
            jump_to_newest_file: false,
            mouse_click_actions: MouseClickActions::default(),
            confirm_mouse_delete: true,
            editor_path: String::new(),
            actual_size_follows_scaling: false,
            pixel_sharp_from: PixelSharpFrom::Percent200,
            wheel_actions: WheelActions::default(),
            shortcuts: std::collections::BTreeMap::new(),
        }
    }
}

impl Settings {
    /// Save options for `format`, from the remembered choices (out-of-range qualities clamped).
    pub fn save_options(&self, format: rgview_codecs::SaveFormat) -> rgview_codecs::SaveOptions {
        rgview_codecs::SaveOptions {
            format,
            jpeg_quality: self.jpeg_quality.clamp(1, 100),
            webp_lossless: self.webp_lossless,
            webp_quality: self.webp_quality.clamp(1, 100),
            tiff_compression: self.tiff_compression.into(),
        }
    }

    /// Remembers the choices made in the save options box.
    pub fn remember_save_options(&mut self, options: &rgview_codecs::SaveOptions) {
        use rgview_codecs::SaveFormat;
        match options.format {
            SaveFormat::Jpeg => self.jpeg_quality = options.jpeg_quality,
            SaveFormat::WebP => {
                self.webp_lossless = options.webp_lossless;
                self.webp_quality = options.webp_quality;
            }
            SaveFormat::Tiff => self.tiff_compression = options.tiff_compression.into(),
            SaveFormat::Png | SaveFormat::Gif => {}
        }
    }
}

impl Settings {
    /// The JSON text that would be saved: only keys that differ from the defaults, plus the
    /// format version (CFG-02).
    pub fn to_saved_json(&self) -> String {
        let defaults = to_map(&Settings::default());
        let mut saved = Map::new();
        for (key, value) in to_map(self) {
            if key == VERSION_KEY || defaults.get(&key) != Some(&value) {
                saved.insert(key, value);
            }
        }
        let mut text = serde_json::to_string_pretty(&Value::Object(saved))
            .expect("a JSON map always serialises");
        text.push('\n');
        text
    }
}

fn to_map(settings: &Settings) -> Map<String, Value> {
    match serde_json::to_value(settings) {
        Ok(Value::Object(map)) => map,
        _ => unreachable!("Settings always serialises to a JSON object"),
    }
}

/// What happened when the settings file was read at startup.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadOutcome {
    /// No settings file yet: use the defaults.
    Missing,
    /// The file was read.
    Loaded(Settings),
    /// The file was broken and has been renamed to `rgview.json.bad` (CFG-03). Use the
    /// defaults and tell the user once. `renamed` is false if the rename itself failed.
    Recovered { problem: String, renamed: bool },
    /// The file could not be read at all (for example, no permission). Use the defaults
    /// for this session and leave the file alone.
    Unreadable { problem: String },
    /// The file is in an older format. Ask before resetting (CFG-05).
    NeedsUpgrade { found_version: u32 },
}

impl LoadOutcome {
    /// The settings to run with: the loaded ones, or the defaults.
    pub fn settings(&self) -> Settings {
        match self {
            LoadOutcome::Loaded(s) => s.clone(),
            _ => Settings::default(),
        }
    }
}

/// Reads and writes `rgview.json` in one folder.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    dir: PathBuf,
}

impl SettingsStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The per-OS settings folder from spec section 7:
    /// `%LocalAppData%\RGView`, `~/Library/Application Support/RGView`, or
    /// `$XDG_DATA_HOME/RGView` (default `~/.local/share/RGView`).
    pub fn default_dir() -> Option<PathBuf> {
        directories::BaseDirs::new().map(|b| b.data_local_dir().join("RGView"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(SETTINGS_FILE)
    }

    pub fn bad_path(&self) -> PathBuf {
        self.dir.join(BAD_SETTINGS_FILE)
    }

    /// Reads the settings file. Never fails: every problem becomes a [`LoadOutcome`].
    pub fn load(&self) -> LoadOutcome {
        let path = self.path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return LoadOutcome::Missing,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                // Not valid UTF-8: the file is damaged rather than unreadable.
                return self.recover(format!("the file is not valid text ({e})"));
            }
            Err(e) => return LoadOutcome::Unreadable { problem: e.to_string() },
        };

        match parse(&text) {
            Ok(Parsed::Settings(settings)) => LoadOutcome::Loaded(*settings),
            Ok(Parsed::OlderVersion(found_version)) => LoadOutcome::NeedsUpgrade { found_version },
            Err(problem) => self.recover(problem),
        }
    }

    fn recover(&self, problem: String) -> LoadOutcome {
        let renamed = match fs::rename(self.path(), self.bad_path()) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("could not rename broken settings file: {e}");
                false
            }
        };
        LoadOutcome::Recovered { problem, renamed }
    }

    /// Writes the settings atomically: a temporary file in the same folder, flushed to disk,
    /// then renamed over `rgview.json` (CFG-02, NFR-REL-01).
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{SETTINGS_FILE}.tmp"));
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(settings.to_saved_json().as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, self.path())
    }

    /// Resets to defaults after the user agreed to an upgrade reset (CFG-05).
    pub fn reset(&self) -> io::Result<()> {
        self.save(&Settings::default())
    }
}

enum Parsed {
    Settings(Box<Settings>),
    OlderVersion(u32),
}

fn parse(text: &str) -> Result<Parsed, String> {
    // Windows editors (Notepad's "UTF-8 with BOM", PowerShell 5) may start the file with a
    // byte-order mark, which JSON does not allow.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let strict = jsonc::to_strict_json(text);
    let value: Value = serde_json::from_str(&strict).map_err(|e| e.to_string())?;
    let Value::Object(map) = &value else {
        return Err("the file does not contain a settings object".into());
    };

    if let Some(version) = map.get(VERSION_KEY) {
        let version = version
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("{VERSION_KEY} is not a whole number"))?;
        if version < CURRENT_CONFIG_VERSION {
            return Ok(Parsed::OlderVersion(version));
        }
    }

    for key in map.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            log::info!("ignoring unknown setting {key:?}");
        }
    }

    let mut settings: Settings = serde_json::from_value(value).map_err(|e| e.to_string())?;
    settings.config_version = CURRENT_CONFIG_VERSION;
    Ok(Parsed::Settings(Box::new(settings)))
}

const KNOWN_KEYS: &[&str] = &[
    "ConfigVersion",
    "Theme",
    "Renderer",
    "ShowGallery",
    "ZoomMode",
    "SortBy",
    "SortOrder",
    "ColourManagement",
    "JpegQuality",
    "WebpLossless",
    "WebpQuality",
    "TiffCompression",
    "CheckerboardMode",
    "Background",
    "SlideshowInterval",
    "SlideshowCountdown",
    "EnableFreePan",
    "EnableFileWatcher",
    "JumpToNewestFile",
    "MouseClickActions",
    "ConfirmMouseDelete",
    "EditorPath",
    "ActualSizeFollowsScaling",
    "PixelSharpFrom",
    "WheelActions",
    "Shortcuts",
];

/// Saves settings on a background thread so the UI thread never touches the disk (RUST-03).
/// If several saves queue up, only the newest is written.
#[derive(Clone)]
pub struct SettingsSaver {
    tx: mpsc::Sender<Settings>,
}

impl SettingsSaver {
    pub fn spawn(store: SettingsStore) -> Self {
        let (tx, rx) = mpsc::channel::<Settings>();
        thread::Builder::new()
            .name("settings-saver".into())
            .spawn(move || {
                while let Ok(mut latest) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    match store.save(&latest) {
                        Ok(()) => log::debug!("settings saved"),
                        Err(e) => log::error!("could not save settings: {e}"),
                    }
                }
            })
            .expect("failed to start the settings thread");
        Self { tx }
    }

    pub fn save(&self, settings: Settings) {
        let _ = self.tx.send(settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rgview-test-{name}-{}-{:?}",
                std::process::id(),
                thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn store_with(name: &str, contents: Option<&str>) -> (TempDir, SettingsStore) {
        let dir = TempDir::new(name);
        let store = SettingsStore::new(&dir.0);
        if let Some(c) = contents {
            fs::write(store.path(), c).unwrap();
        }
        (dir, store)
    }

    #[test]
    fn missing_file_gives_defaults() {
        let (_d, store) = store_with("missing", None);
        let outcome = store.load();
        assert_eq!(outcome, LoadOutcome::Missing);
        assert_eq!(outcome.settings(), Settings::default());
    }

    #[test]
    fn mouse_bindings_default_to_section_5_3() {
        let m = Settings::default().mouse_click_actions;
        assert_eq!(m.command(MouseButton::LeftClick), None);
        assert_eq!(m.command(MouseButton::LeftDoubleClick), Some(Command::ToggleFullScreen));
        assert_eq!(m.command(MouseButton::RightClick), Some(Command::OpenContextMenu));
        assert_eq!(m.command(MouseButton::WheelClick), Some(Command::SetZoomForMouseClick));
        assert_eq!(m.command(MouseButton::XButton1), Some(Command::ViewPrevious));
        assert_eq!(m.command(MouseButton::XButton2), Some(Command::ViewNext));
    }

    #[test]
    fn one_changed_mouse_binding_keeps_the_others() {
        let text = r#"{ "MouseClickActions": { "XButton1": "OpenEditingApp", "RightClick": "Nonsense" } }"#;
        let (_d, store) = store_with("mouse", Some(text));
        let m = store.load().settings().mouse_click_actions;
        assert_eq!(m.command(MouseButton::XButton1), Some(Command::OpenEditingApp));
        assert_eq!(m.command(MouseButton::XButton2), Some(Command::ViewNext), "default kept");
        assert_eq!(m.command(MouseButton::RightClick), None, "unknown command is no command");
        // Saving and reading back keeps the binding.
        let mut s = Settings::default();
        s.mouse_click_actions.set(MouseButton::WheelClick, Some(Command::Delete));
        s.mouse_click_actions.set(MouseButton::XButton2, None);
        let Parsed::Settings(back) = parse(&s.to_saved_json()).unwrap() else { panic!() };
        assert_eq!(
            back.mouse_click_actions.command(MouseButton::WheelClick),
            Some(Command::Delete)
        );
        assert_eq!(back.mouse_click_actions.command(MouseButton::XButton2), None);
    }

    #[test]
    fn phase_5_settings_round_trip() {
        let mut s = Settings {
            actual_size_follows_scaling: true,
            pixel_sharp_from: PixelSharpFrom::Never,
            ..Default::default()
        };
        s.wheel_actions.alt_wheel = WheelAction::None;
        s.shortcuts.insert("ViewNext".into(), "Space".into());
        let text = s.to_saved_json();
        assert!(text.contains("\"PixelSharpFrom\": \"Never\""), "{text}");
        let Parsed::Settings(back) = parse(&text).unwrap() else { panic!() };
        assert_eq!(*back, s);
        // Defaults: 200%, true 1:1, the wheel as decided.
        let d = Settings::default();
        assert_eq!(d.pixel_sharp_from.zoom(), Some(2.0));
        assert!(!d.actual_size_follows_scaling);
        assert_eq!(d.wheel_actions.shift_wheel, WheelAction::PanLeftRight);
        assert_eq!(d.wheel_actions.alt_wheel, WheelAction::NextPrevious);
        assert_eq!(d.wheel_actions.sideways, WheelAction::PanLeftRight);
        // A wrong value type is still a broken file (CFG-03).
        assert!(parse(r#"{ "PixelSharpFrom": "300%" }"#).is_err());
    }

    #[test]
    fn phase_4_defaults() {
        let s = Settings::default();
        assert!(s.enable_free_pan && s.enable_file_watcher && s.confirm_mouse_delete);
        assert!(!s.jump_to_newest_file);
        assert!(s.editor_path.is_empty());
        assert_eq!(Settings::default().to_saved_json(), "{\n  \"ConfigVersion\": 1\n}\n");
    }

    #[test]
    fn colour_management_is_on_for_a_new_user() {
        // Spec 4.3: on by default, so a new user (no rgview.json, or no key) sees true colours.
        let (_d, store) = store_with("new-user", None);
        assert!(store.load().settings().colour_management);
        let (_d, store) = store_with("no-key", Some(r#"{ "ShowGallery": false }"#));
        assert!(store.load().settings().colour_management);
    }

    #[test]
    fn file_overrides_defaults_key_by_key() {
        let (_d, store) = store_with("partial", Some(r#"{ "Theme": "Dark" }"#));
        let s = store.load().settings();
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.renderer, RendererChoice::Auto);
        assert!(s.show_gallery);
    }

    #[test]
    fn comments_and_trailing_commas_are_accepted() {
        let text = "{\n  // use OpenGL on this PC\n  \"Renderer\": \"OpenGL\",\n  \"ShowGallery\": false,\n}\n";
        let (_d, store) = store_with("jsonc", Some(text));
        let s = store.load().settings();
        assert_eq!(s.renderer, RendererChoice::OpenGl);
        assert!(!s.show_gallery);
    }

    #[test]
    fn byte_order_mark_is_accepted() {
        let (_d, store) = store_with("bom", Some("\u{feff}{ \"Theme\": \"Dark\" }"));
        assert_eq!(store.load().settings().theme, Theme::Dark);
    }

    #[test]
    fn missing_closing_brace_is_recovered_at09() {
        let (_d, store) = store_with("brace", Some("{\n  \"Theme\": \"Dark\"\n"));
        let outcome = store.load();
        assert!(matches!(outcome, LoadOutcome::Recovered { renamed: true, .. }), "{outcome:?}");
        assert_eq!(outcome.settings(), Settings::default());
        assert!(!store.path().exists());
        assert!(store.bad_path().exists());
    }

    #[test]
    fn wrong_value_type_is_recovered() {
        let (_d, store) = store_with("type", Some(r#"{ "ShowGallery": "yes" }"#));
        assert!(matches!(store.load(), LoadOutcome::Recovered { .. }));
        assert!(store.bad_path().exists());
    }

    #[test]
    fn unknown_enum_value_is_recovered() {
        let (_d, store) = store_with("enum", Some(r#"{ "Theme": "Purple" }"#));
        assert!(matches!(store.load(), LoadOutcome::Recovered { .. }));
    }

    #[test]
    fn non_object_is_recovered() {
        let (_d, store) = store_with("array", Some("[1, 2]"));
        assert!(matches!(store.load(), LoadOutcome::Recovered { .. }));
    }

    #[test]
    fn save_options_are_remembered_and_saved_by_name() {
        let mut s = Settings::default();
        let mut o = s.save_options(rgview_codecs::SaveFormat::Tiff);
        assert_eq!(o.jpeg_quality, 90);
        o.tiff_compression = rgview_codecs::TiffCompression::Zip;
        s.remember_save_options(&o);
        let mut j = s.save_options(rgview_codecs::SaveFormat::Jpeg);
        j.jpeg_quality = 75;
        s.remember_save_options(&j);
        let text = s.to_saved_json();
        assert!(text.contains("\"TiffCompression\": \"ZIP\""), "{text}");
        assert!(text.contains("\"JpegQuality\": 75"), "{text}");
        assert!(!text.contains("ColourManagement"), "defaults are not saved");
        let (_d, store) = store_with("save-options", Some(&text));
        assert_eq!(store.load().settings(), s);
    }

    #[test]
    fn out_of_range_quality_is_clamped() {
        let s = Settings { jpeg_quality: 0, webp_quality: 255, ..Settings::default() };
        let o = s.save_options(rgview_codecs::SaveFormat::Jpeg);
        assert_eq!((o.jpeg_quality, o.webp_quality), (1, 100));
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let (_d, store) = store_with("unknown", Some(r#"{ "Future": 1, "Theme": "Light" }"#));
        assert_eq!(store.load().settings().theme, Theme::Light);
    }

    #[test]
    fn older_version_needs_upgrade_and_file_is_untouched() {
        let text = r#"{ "ConfigVersion": 0, "Theme": 3 }"#;
        let (_d, store) = store_with("old", Some(text));
        assert_eq!(store.load(), LoadOutcome::NeedsUpgrade { found_version: 0 });
        assert_eq!(fs::read_to_string(store.path()).unwrap(), text);
    }

    #[test]
    fn reset_after_upgrade_writes_defaults() {
        let (_d, store) = store_with("reset", Some(r#"{ "ConfigVersion": 0 }"#));
        store.reset().unwrap();
        assert_eq!(store.load(), LoadOutcome::Loaded(Settings::default()));
    }

    #[test]
    fn save_writes_only_changed_keys_plus_version() {
        let s = Settings { theme: Theme::Dark, ..Settings::default() };
        let v: Value = serde_json::from_str(&s.to_saved_json()).unwrap();
        let map = v.as_object().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map["Theme"], "Dark");
        assert_eq!(map["ConfigVersion"], CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn save_round_trips_and_leaves_no_temp_file() {
        let (_d, store) = store_with("roundtrip", None);
        let s = Settings {
            theme: Theme::Light,
            renderer: RendererChoice::Software,
            show_gallery: false,
            ..Settings::default()
        };
        store.save(&s).unwrap();
        assert_eq!(store.load(), LoadOutcome::Loaded(s));
        assert!(!store.dir().join("rgview.json.tmp").exists());
    }

    #[test]
    fn save_creates_the_folder() {
        let dir = TempDir::new("mkdir");
        let store = SettingsStore::new(dir.0.join("nested").join("RGView"));
        store.save(&Settings::default()).unwrap();
        assert!(store.path().exists());
    }

    #[test]
    fn known_keys_match_the_settings_struct() {
        let mut keys: Vec<String> = to_map(&Settings::default()).keys().cloned().collect();
        keys.sort();
        let mut known: Vec<&str> = KNOWN_KEYS.to_vec();
        known.sort();
        assert_eq!(keys, known);
    }

    #[test]
    fn renderer_names_match_the_spec() {
        for (choice, name) in [
            (RendererChoice::Auto, "\"Auto\""),
            (RendererChoice::Gpu, "\"GPU\""),
            (RendererChoice::OpenGl, "\"OpenGL\""),
            (RendererChoice::Software, "\"Software\""),
        ] {
            assert_eq!(serde_json::to_string(&choice).unwrap(), name);
        }
    }
}
