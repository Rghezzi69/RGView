// SPDX-License-Identifier: GPL-3.0-or-later
//! Keyboard shortcuts (spec 4.4): one per command at most, shown in its menu; any command can
//! have one (the maintainer's decision, 2026-11-26).
//!
//! A shortcut is written as Slint key names joined by `+`, modifiers first, for example
//! `Control+Shift+S` or `RightArrow`. The settings file holds only the user's changes
//! (`"Shortcuts": { "ViewNext": "Space", "ToggleAnimation": "" }`; empty means none).

use std::collections::BTreeMap;

use crate::command::Command;

/// The built-in shortcuts, by command text form.
pub const DEFAULT_SHORTCUTS: &[(&str, &str)] = &[
    ("OpenFile", "Control+O"),
    ("SaveAs", "Control+Shift+S"),
    ("Print", "Control+P"),
    ("OpenEditingApp", "Control+E"),
    ("CopyImage", "Control+C"),
    ("CopyImagePath", "Control+Shift+C"),
    ("PasteImage", "Control+V"),
    ("Rotate:Left", "Control+L"),
    ("Rotate:Right", "Control+R"),
    ("Delete", "Delete"),
    ("ZoomIn", "Control+Equals"),
    ("ZoomOut", "Control+HyphenMinus"),
    ("SetZoomMode:Fit", "Control+Digit0"),
    ("SetZoomMode:ActualSize", "Control+Digit1"),
    ("ToggleFullScreen", "F11"),
    ("ToggleSlideshow", "F5"),
    ("ViewNext", "RightArrow"),
    ("ViewPrevious", "LeftArrow"),
    ("ViewFirst", "Home"),
    ("ViewLast", "End"),
    ("GoTo", "Control+G"),
    // Folders on Ctrl+Page Up/Down; Ctrl+arrows pan (the maintainer's decision, 2026-11-26).
    ("ViewNextFolder", "Control+PageDown"),
    ("ViewPreviousFolder", "Control+PageUp"),
    ("PanLeft", "Control+LeftArrow"),
    ("PanRight", "Control+RightArrow"),
    ("PanUp", "Control+UpArrow"),
    ("PanDown", "Control+DownArrow"),
    ("PanToLeft", "Control+Home"),
    ("PanToRight", "Control+End"),
    ("ViewNextFrame", "PageDown"),
    ("ViewPreviousFrame", "PageUp"),
    ("ToggleAnimation", "Space"),
    ("OpenSettings", "Control+Comma"),
];

/// Keys a shortcut must not use: Esc closes tools, boxes and full screen; Tab and Return move
/// and press in dialogs and Settings (NFR-A11Y-01).
pub const RESERVED_KEYS: &[&str] = &["Escape", "Tab", "Backtab", "Return"];

/// Every command's shortcut: the defaults with the user's `overrides` applied. Commands with
/// none are left out.
pub fn effective(overrides: &BTreeMap<String, String>) -> BTreeMap<Command, String> {
    let mut map: BTreeMap<String, String> =
        DEFAULT_SHORTCUTS.iter().map(|&(c, k)| (c.to_owned(), k.to_owned())).collect();
    for (command, keys) in overrides {
        map.insert(command.clone(), keys.clone());
    }
    map.into_iter()
        .filter(|(_, keys)| !keys.is_empty())
        .filter_map(|(command, keys)| match command.parse::<Command>() {
            Ok(c) => Some((c, keys)),
            Err(e) => {
                log::warn!("shortcut: {e}");
                None
            }
        })
        .collect()
}

/// The overrides that give `wanted` (every command's shortcut, as the user set them): only the
/// commands that differ from the defaults, with "" for a default removed.
pub fn overrides_for(wanted: &BTreeMap<Command, String>) -> BTreeMap<String, String> {
    let defaults: BTreeMap<&str, &str> = DEFAULT_SHORTCUTS.iter().copied().collect();
    let mut out = BTreeMap::new();
    for command in Command::all() {
        let name = command.to_string();
        let now = wanted.get(&command).map_or("", String::as_str);
        let default = defaults.get(name.as_str()).copied().unwrap_or("");
        if now != default {
            out.insert(name, now.to_owned());
        }
    }
    out
}

/// The command already using `keys`, if any.
pub fn owner_of(shortcuts: &BTreeMap<Command, String>, keys: &str) -> Option<Command> {
    shortcuts.iter().find(|(_, k)| k.as_str() == keys).map(|(&c, _)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_commands_with_unique_keys() {
        let mut keys: Vec<&str> = DEFAULT_SHORTCUTS.iter().map(|(_, k)| *k).collect();
        for (command, _) in DEFAULT_SHORTCUTS {
            assert!(command.parse::<Command>().is_ok(), "{command}");
        }
        keys.sort();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "two commands share a key");
        assert!(DEFAULT_SHORTCUTS.iter().all(|(_, k)| !RESERVED_KEYS.contains(k)));
    }

    #[test]
    fn overrides_change_add_and_remove() {
        let mut o = BTreeMap::new();
        o.insert("ViewNext".to_owned(), "Space".to_owned());
        o.insert("ToggleAnimation".to_owned(), String::new());
        o.insert("PanToTop".to_owned(), "Control+Shift+Home".to_owned());
        let e = effective(&o);
        assert_eq!(e[&Command::ViewNext], "Space");
        assert!(!e.contains_key(&Command::ToggleAnimation));
        assert_eq!(e[&Command::PanToTop], "Control+Shift+Home");
        assert_eq!(e[&Command::PanLeft], "Control+LeftArrow", "pan keys");
        assert_eq!(e[&Command::ViewNextFolder], "Control+PageDown", "folders moved");
        assert_eq!(e[&Command::OpenFile], "Control+O", "untouched default");
        // And back: only the differences are saved.
        assert_eq!(overrides_for(&e), o);
        assert!(overrides_for(&effective(&BTreeMap::new())).is_empty());
    }

    #[test]
    fn owner_finds_the_command_using_a_key() {
        let e = effective(&BTreeMap::new());
        assert_eq!(owner_of(&e, "F11"), Some(Command::ToggleFullScreen));
        assert_eq!(owner_of(&e, "F12"), None);
    }
}
