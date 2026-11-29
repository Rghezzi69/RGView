// SPDX-License-Identifier: GPL-3.0-or-later
//! Core of RGView: commands and the dispatcher, settings, logging and launch state.
//!
//! Nothing in this crate needs a window, so all of it is unit-testable.

#![forbid(unsafe_code)]

pub mod cli;
pub mod colour_text;
pub mod command;
pub mod folder;
pub mod jsonc;
pub mod launch;
pub mod loader;
pub mod logging;
pub mod print;
pub mod settings;
pub mod shortcuts;
pub mod watcher;
