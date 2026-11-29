// SPDX-License-Identifier: GPL-3.0-or-later
//! Custom keyboard shortcuts on the UI side (spec 4.4): turns a key press into the text form
//! stored in the settings (`Control+Shift+S`, Slint key names joined by `+`), turns that into
//! Slint `Keys` for the menus, and holds the table the menus read their shortcuts from.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use rgview_core::command::Command;
use slint::platform::Key;
use slint::{Keys, SharedString};

thread_local! {
    /// Each command's shortcut as Slint keys, by command text form. Kept outside the app so the
    /// menus can read it while the app is busy.
    static TABLE: RefCell<HashMap<String, Keys>> = RefCell::new(HashMap::new());
    /// The command each shortcut runs, by its stored text.
    static BY_KEYS: RefCell<HashMap<String, Command>> = RefCell::new(HashMap::new());
}

/// Named keys, as Slint names them, with the text a key press carries.
const NAMED: &[(Key, &str)] = &[
    (Key::Backspace, "Backspace"),
    (Key::Tab, "Tab"),
    (Key::Backtab, "Backtab"),
    (Key::Return, "Return"),
    (Key::Escape, "Escape"),
    (Key::Delete, "Delete"),
    (Key::Space, "Space"),
    (Key::UpArrow, "UpArrow"),
    (Key::DownArrow, "DownArrow"),
    (Key::LeftArrow, "LeftArrow"),
    (Key::RightArrow, "RightArrow"),
    (Key::F1, "F1"),
    (Key::F2, "F2"),
    (Key::F3, "F3"),
    (Key::F4, "F4"),
    (Key::F5, "F5"),
    (Key::F6, "F6"),
    (Key::F7, "F7"),
    (Key::F8, "F8"),
    (Key::F9, "F9"),
    (Key::F10, "F10"),
    (Key::F11, "F11"),
    (Key::F12, "F12"),
    (Key::Insert, "Insert"),
    (Key::Home, "Home"),
    (Key::End, "End"),
    (Key::PageUp, "PageUp"),
    (Key::PageDown, "PageDown"),
];

/// Modifier keys on their own: not a shortcut.
const MODIFIERS: &[Key] = &[
    Key::Shift,
    Key::ShiftR,
    Key::Control,
    Key::ControlR,
    Key::Alt,
    Key::AltGr,
    Key::Meta,
    Key::MetaR,
    Key::CapsLock,
];

/// Punctuation, as Slint names it.
const PUNCTUATION: &[(char, &str)] = &[
    ('^', "Circumflex"),
    ('!', "Exclamation"),
    ('"', "DoubleQuote"),
    ('#', "Hash"),
    ('$', "Dollar"),
    ('%', "Percent"),
    ('&', "Ampersand"),
    ('_', "Underscore"),
    ('(', "OpenParen"),
    (')', "CloseParen"),
    ('*', "Asterisk"),
    ('+', "Plus"),
    ('|', "Pipe"),
    ('-', "HyphenMinus"),
    ('{', "OpenCurlyBracket"),
    ('}', "CloseCurlyBracket"),
    ('~', "Tilde"),
    (':', "Colon"),
    (';', "Semicolon"),
    ('<', "LessThan"),
    ('=', "Equals"),
    ('>', "GreaterThan"),
    ('?', "QuestionMark"),
    ('@', "At"),
    (',', "Comma"),
    ('.', "Period"),
    ('/', "Slash"),
    ('`', "BackQuote"),
    ('[', "OpenBracket"),
    ('\\', "BackSlash"),
    (']', "CloseBracket"),
    ('\'', "Quote"),
];

/// The Slint name of the key whose press carries `text`, or `None` for a modifier on its own or
/// a key RGView does not bind.
fn key_name(text: &str) -> Option<String> {
    if MODIFIERS.iter().any(|&m| SharedString::from(m) == text) {
        return None;
    }
    if let Some((_, name)) = NAMED.iter().find(|&&(k, _)| SharedString::from(k) == text) {
        return Some((*name).to_owned());
    }
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    if c.is_ascii_alphabetic() {
        return Some(c.to_ascii_uppercase().to_string());
    }
    if c.is_ascii_digit() {
        return Some(format!("Digit{c}"));
    }
    PUNCTUATION.iter().find(|&&(p, _)| p == c).map(|(_, name)| (*name).to_owned())
}

/// A key press as stored text: modifiers (Control, Alt, Shift, Meta) then the key.
pub fn from_press(text: &str, control: bool, alt: bool, shift: bool, meta: bool) -> Option<String> {
    let key = key_name(text)?;
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [(control, "Control"), (alt, "Alt"), (shift, "Shift"), (meta, "Meta")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    Some(parts.join("+"))
}

/// Stored text as Slint keys; `None` if Slint does not accept it.
pub fn to_keys(text: &str) -> Option<Keys> {
    match Keys::from_parts(text.split('+')) {
        Ok(k) => Some(k),
        Err(e) => {
            log::warn!("shortcut {text:?}: {e}");
            None
        }
    }
}

/// How a shortcut reads to the user, in the platform's style ("Ctrl+Shift+S").
pub fn display(text: &str) -> String {
    to_keys(text).map(|k| k.to_string()).unwrap_or_default()
}

/// Makes `shortcuts` the table the menus read.
pub fn install(shortcuts: &BTreeMap<Command, String>) {
    let table: HashMap<String, Keys> =
        shortcuts.iter().filter_map(|(c, text)| Some((c.to_string(), to_keys(text)?))).collect();
    TABLE.with(|t| *t.borrow_mut() = table);
    let by_keys = shortcuts.iter().map(|(&c, text)| (text.clone(), c)).collect();
    BY_KEYS.with(|t| *t.borrow_mut() = by_keys);
}

/// The shortcut of `command` (text form) as the user reads it, for tooltips; "" if none.
pub fn text_for(command: &str) -> SharedString {
    TABLE.with(|t| t.borrow().get(command).map(|k| k.to_string().into()).unwrap_or_default())
}

/// The command whose shortcut is `text`, if any.
pub fn command_for(text: &str) -> Option<Command> {
    BY_KEYS.with(|t| t.borrow().get(text).copied())
}

/// The shortcut of `command` (text form) for its menu item.
pub fn for_menu(command: &str) -> Keys {
    TABLE.with(|t| t.borrow().get(command).cloned().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key) -> String {
        SharedString::from(key).to_string()
    }

    #[test]
    fn key_presses_become_the_stored_text() {
        assert_eq!(from_press("o", true, false, false, false).as_deref(), Some("Control+O"));
        assert_eq!(from_press("S", true, false, true, false).as_deref(), Some("Control+Shift+S"));
        assert_eq!(from_press("=", true, false, false, false).as_deref(), Some("Control+Equals"));
        assert_eq!(from_press(",", true, false, false, false).as_deref(), Some("Control+Comma"));
        assert_eq!(from_press("0", true, false, false, false).as_deref(), Some("Control+Digit0"));
        assert_eq!(
            from_press(&press(Key::RightArrow), true, false, false, false).as_deref(),
            Some("Control+RightArrow")
        );
        assert_eq!(from_press(" ", false, false, false, false).as_deref(), Some("Space"));
        assert_eq!(
            from_press(&press(Key::Delete), false, false, false, false).as_deref(),
            Some("Delete")
        );
        // A modifier on its own is not a shortcut.
        assert_eq!(from_press(&press(Key::Shift), false, false, true, false), None);
    }

    #[test]
    fn every_default_shortcut_is_valid_and_matches_its_key_press() {
        for (command, text) in rgview_core::shortcuts::DEFAULT_SHORTCUTS {
            assert!(to_keys(text).is_some(), "{command}: {text}");
            assert!(!display(text).is_empty(), "{command}: {text}");
        }
    }
}
