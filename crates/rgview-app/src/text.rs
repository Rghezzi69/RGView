// SPDX-License-Identifier: GPL-3.0-or-later
//! Messages built in Rust come from `ui/strings.slint`, so every string RGView shows is in the
//! Slint files and marked for translation (NFR-I18N-01). Use on the UI thread:
//! `text!(invoke_saved, name)` gives the text of `Strings.saved(name)`.

use std::cell::RefCell;

use slint::{ComponentHandle, SharedString};

use crate::{MainWindow, Strings};

thread_local! {
    static WINDOW: RefCell<Option<slint::Weak<MainWindow>>> = const { RefCell::new(None) };
}

/// Called once at start-up with the window whose `Strings` global holds the texts.
pub fn install(window: &MainWindow) {
    WINDOW.with(|w| *w.borrow_mut() = Some(window.as_weak()));
}

/// The text `f` picks from `Strings`; empty if there is no window (unit tests).
pub fn get(f: impl FnOnce(&Strings<'_>) -> SharedString) -> String {
    WINDOW.with(|w| {
        w.borrow()
            .as_ref()
            .and_then(slint::Weak::upgrade)
            .map(|window| f(&window.global::<Strings>()).to_string())
            .unwrap_or_default()
    })
}

/// `text!(invoke_name, arg, …)`: a message from `ui/strings.slint`, with its `{}` filled in.
/// Text arguments are `&str` or `String`; counts are `i32`.
#[macro_export]
macro_rules! text {
    ($f:ident $(, $a:expr)* $(,)?) => {
        $crate::text::get(|s| s.$f($( ($a).into() ),*))
    };
}
