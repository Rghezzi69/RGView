// SPDX-License-Identifier: GPL-3.0-or-later
//! Command line (spec 4.4): `rgview "<paths>"`, `--log`, `--set-default-viewer`,
//! `--unset-default-viewer`.

use std::ffi::OsString;
use std::path::PathBuf;

/// Parsed command line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommandLine {
    /// Files or a folder to open.
    pub paths: Vec<PathBuf>,
    /// Write a diagnostic log to the settings folder (NFR-LOG-01).
    pub log: bool,
    /// Register file associations on Windows (PLAT-03, Phase 6).
    pub set_default_viewer: bool,
    /// Remove them again (the maintainer's decision, 2026-11-26).
    pub unset_default_viewer: bool,
    /// Options that were not recognised, reported in the log.
    pub unknown: Vec<String>,
}

impl CommandLine {
    /// Parses the arguments after the program name. Everything after `--` is a path.
    pub fn parse<I: IntoIterator<Item = OsString>>(args: I) -> Self {
        let mut cl = CommandLine::default();
        let mut only_paths = false;
        for arg in args {
            if !only_paths {
                match arg.to_str() {
                    Some("--") => {
                        only_paths = true;
                        continue;
                    }
                    Some("--log") => {
                        cl.log = true;
                        continue;
                    }
                    Some("--set-default-viewer") => {
                        cl.set_default_viewer = true;
                        continue;
                    }
                    Some("--unset-default-viewer") => {
                        cl.unset_default_viewer = true;
                        continue;
                    }
                    Some(s) if s.starts_with("--") => {
                        cl.unknown.push(s.to_owned());
                        continue;
                    }
                    _ => {}
                }
            }
            cl.paths.push(PathBuf::from(arg));
        }
        cl
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> CommandLine {
        CommandLine::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn paths_and_flags() {
        let cl = parse(&["--log", r"C:\Photos\a b.jpg", r"D:\x"]);
        assert!(cl.log);
        assert!(!cl.set_default_viewer);
        assert_eq!(cl.paths, vec![PathBuf::from(r"C:\Photos\a b.jpg"), PathBuf::from(r"D:\x")]);
    }

    #[test]
    fn double_dash_ends_options() {
        let cl = parse(&["--", "--log"]);
        assert!(!cl.log);
        assert_eq!(cl.paths, vec![PathBuf::from("--log")]);
    }

    #[test]
    fn unknown_options_are_collected() {
        let cl = parse(&["--zoom=2", "--set-default-viewer"]);
        assert_eq!(cl.unknown, vec!["--zoom=2".to_owned()]);
        assert!(cl.set_default_viewer);
        assert!(cl.paths.is_empty());
        assert!(parse(&["--unset-default-viewer"]).unset_default_viewer);
    }
}
