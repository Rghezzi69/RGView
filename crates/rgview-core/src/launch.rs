// SPDX-License-Identifier: GPL-3.0-or-later
//! Renderer fallback (RUST-02).
//!
//! Before the window opens, the renderer being tried is written to `launch-state.json` as
//! `Pending`. `Pending` is cleared when the first frame is drawn, and also when the app closes
//! normally (the clean-exit marker), so closing a slow-starting window is not mistaken for a
//! failure (the maintainer's decision, 2026-11-25). If a launch crashes, is killed, or fails before its
//! first frame, the next launch sees the leftover `Pending`, moves one step down the fallback
//! chain, and tells the user.
//!
//! The chain depends on the platform (the maintainer's decision, 2026-11-25): OpenGL → GPU → Software on
//! Windows, where Slint's GPU renderer cannot hold 60 fps while the mouse wheel is turning, and
//! GPU → OpenGL → Software elsewhere. In `Auto` mode the step down is remembered, so a PC whose
//! first renderer crashes is not made to crash on every second launch. The `Renderer` setting
//! picks the first renderer instead; the others follow in chain order, and Software is always
//! the last resort.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::settings::RendererChoice;

/// Name of the launch-state file inside the settings folder.
pub const LAUNCH_STATE_FILE: &str = "launch-state.json";

/// A concrete renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Renderer {
    #[serde(rename = "GPU")]
    Gpu,
    #[serde(rename = "OpenGL")]
    OpenGl,
    Software,
}

impl Renderer {
    /// Name shown to the user.
    pub fn display_name(self) -> &'static str {
        match self {
            Renderer::Gpu => "GPU",
            Renderer::OpenGl => "OpenGL",
            Renderer::Software => "Software",
        }
    }

    /// Slint renderer name for the winit backend.
    pub fn slint_name(self) -> &'static str {
        match self {
            Renderer::Gpu => "femtovg-wgpu",
            Renderer::OpenGl => "femtovg",
            Renderer::Software => "software",
        }
    }
}

/// The fallback chain on Windows.
const OPENGL_FIRST: &[Renderer] = &[Renderer::OpenGl, Renderer::Gpu, Renderer::Software];
/// The fallback chain on macOS (Metal) and, until it can be tested, Linux.
const GPU_FIRST: &[Renderer] = &[Renderer::Gpu, Renderer::OpenGl, Renderer::Software];

/// This platform's fallback chain for `Auto`. Every chain ends with Software.
pub fn platform_chain() -> &'static [Renderer] {
    if cfg!(target_os = "windows") { OPENGL_FIRST } else { GPU_FIRST }
}

/// Contents of `launch-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LaunchState {
    /// Renderer a launch was trying when it last wrote this file, cleared after its first frame.
    pub pending: Option<Renderer>,
    /// Where `Auto` starts. Moves down the chain after a failed launch.
    pub auto_start: Option<Renderer>,
}

/// The renderer to use for this launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RendererPlan {
    pub renderer: Renderer,
    /// Set when the previous launch failed with this renderer, so the user is told.
    pub fell_back_from: Option<Renderer>,
}

/// Picks this launch's renderer and returns the launch state to write before the window opens.
///
/// If the last attempt failed with a renderer in this launch's order, this starts on the one
/// after it. Each fallback therefore moves strictly down the order, which is what stops
/// automatic restarts from looping.
pub fn plan(choice: RendererChoice, state: &LaunchState) -> (RendererPlan, LaunchState) {
    plan_in(platform_chain(), choice, state)
}

/// Called when `failed` could not even be started in this process. Returns the next plan, or
/// `None` if there is nothing left to try.
pub fn step_down(
    choice: RendererChoice,
    state: &LaunchState,
    failed: Renderer,
) -> Option<(RendererPlan, LaunchState)> {
    step_down_in(platform_chain(), choice, state, failed)
}

/// The renderers to try, in order, for this choice.
fn order(chain: &[Renderer], choice: RendererChoice, state: &LaunchState) -> Vec<Renderer> {
    let first = match choice {
        RendererChoice::Auto => {
            let start =
                state.auto_start.and_then(|r| chain.iter().position(|&c| c == r)).unwrap_or(0);
            return chain[start..].to_vec();
        }
        RendererChoice::Software => return vec![Renderer::Software],
        RendererChoice::Gpu => Renderer::Gpu,
        RendererChoice::OpenGl => Renderer::OpenGl,
    };
    std::iter::once(first).chain(chain.iter().copied().filter(|&r| r != first)).collect()
}

fn plan_in(
    chain: &[Renderer],
    choice: RendererChoice,
    state: &LaunchState,
) -> (RendererPlan, LaunchState) {
    let order = order(chain, choice, state);
    let after_failure = state.pending.and_then(|failed| {
        let i = order.iter().position(|&r| r == failed)?;
        order.get(i + 1).map(|&next| (failed, next))
    });

    let mut new_state = state.clone();
    let plan = match after_failure {
        Some((failed, next)) => {
            if choice == RendererChoice::Auto {
                new_state.auto_start = Some(next);
            }
            RendererPlan { renderer: next, fell_back_from: Some(failed) }
        }
        None => RendererPlan { renderer: order[0], fell_back_from: None },
    };
    new_state.pending = Some(plan.renderer);
    (plan, new_state)
}

fn step_down_in(
    chain: &[Renderer],
    choice: RendererChoice,
    state: &LaunchState,
    failed: Renderer,
) -> Option<(RendererPlan, LaunchState)> {
    if failed == Renderer::Software {
        return None;
    }
    let failed_state = LaunchState { pending: Some(failed), ..state.clone() };
    Some(plan_in(chain, choice, &failed_state))
}

/// Reads and writes `launch-state.json`.
#[derive(Debug, Clone)]
pub struct LaunchStateStore {
    path: PathBuf,
}

impl LaunchStateStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { path: dir.into().join(LAUNCH_STATE_FILE) }
    }

    /// Reads the state. A missing or damaged file counts as empty.
    pub fn load(&self) -> LaunchState {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Writes the state atomically.
    pub fn save(&self, state: &LaunchState) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut file = fs::File::create(&tmp)?;
            let text = serde_json::to_string_pretty(state).map_err(io::Error::other)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &self.path)
    }

    /// Records that the first frame was drawn: clears `Pending`.
    pub fn mark_first_frame(&self) -> io::Result<()> {
        self.clear_pending()
    }

    /// The clean-exit marker, written when the app closes normally: clears `Pending`, even if
    /// no frame was drawn yet.
    pub fn mark_clean_exit(&self) -> io::Result<()> {
        self.clear_pending()
    }

    fn clear_pending(&self) -> io::Result<()> {
        let mut state = self.load();
        if state.pending.is_none() {
            return Ok(());
        }
        state.pending = None;
        self.save(&state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Renderer::{Gpu, OpenGl, Software};

    const CHOICES: [RendererChoice; 4] = [
        RendererChoice::Auto,
        RendererChoice::Gpu,
        RendererChoice::OpenGl,
        RendererChoice::Software,
    ];

    fn state(pending: Option<Renderer>, auto_start: Option<Renderer>) -> LaunchState {
        LaunchState { pending, auto_start }
    }

    fn gpu_first(choice: RendererChoice, s: &LaunchState) -> (RendererPlan, LaunchState) {
        plan_in(GPU_FIRST, choice, s)
    }

    fn opengl_first(choice: RendererChoice, s: &LaunchState) -> (RendererPlan, LaunchState) {
        plan_in(OPENGL_FIRST, choice, s)
    }

    #[test]
    fn windows_starts_on_opengl_and_other_platforms_on_gpu() {
        let expected = if cfg!(target_os = "windows") { OpenGl } else { Gpu };
        assert_eq!(plan(RendererChoice::Auto, &LaunchState::default()).0.renderer, expected);
    }

    #[test]
    fn first_launch_starts_at_the_head_of_the_chain() {
        let (plan, new) = gpu_first(RendererChoice::Auto, &LaunchState::default());
        assert_eq!(plan, RendererPlan { renderer: Gpu, fell_back_from: None });
        assert_eq!(new, state(Some(Gpu), None));
        let (plan, new) = opengl_first(RendererChoice::Auto, &LaunchState::default());
        assert_eq!(plan, RendererPlan { renderer: OpenGl, fell_back_from: None });
        assert_eq!(new, state(Some(OpenGl), None));
    }

    #[test]
    fn failed_gpu_launch_falls_back_to_opengl_and_remembers() {
        let (plan, new) = gpu_first(RendererChoice::Auto, &state(Some(Gpu), None));
        assert_eq!(plan.renderer, OpenGl);
        assert_eq!(plan.fell_back_from, Some(Gpu));
        assert_eq!(new, state(Some(OpenGl), Some(OpenGl)));
    }

    #[test]
    fn on_windows_a_failed_opengl_launch_falls_back_to_gpu_then_software() {
        let (plan, new) = opengl_first(RendererChoice::Auto, &state(Some(OpenGl), None));
        assert_eq!(plan, RendererPlan { renderer: Gpu, fell_back_from: Some(OpenGl) });
        assert_eq!(new, state(Some(Gpu), Some(Gpu)));
        let (plan, new) = opengl_first(RendererChoice::Auto, &new);
        assert_eq!(plan, RendererPlan { renderer: Software, fell_back_from: Some(Gpu) });
        assert_eq!(new, state(Some(Software), Some(Software)));
    }

    #[test]
    fn after_a_good_fallback_launch_auto_stays_there() {
        let (plan, _) = gpu_first(RendererChoice::Auto, &state(None, Some(OpenGl)));
        assert_eq!(plan, RendererPlan { renderer: OpenGl, fell_back_from: None });
        let (plan, _) = opengl_first(RendererChoice::Auto, &state(None, Some(Gpu)));
        assert_eq!(plan, RendererPlan { renderer: Gpu, fell_back_from: None });
    }

    #[test]
    fn failed_opengl_launch_falls_back_to_software_when_gpu_was_first() {
        let (plan, _) = gpu_first(RendererChoice::Auto, &state(Some(OpenGl), Some(OpenGl)));
        assert_eq!(plan.renderer, Software);
        assert_eq!(plan.fell_back_from, Some(OpenGl));
    }

    #[test]
    fn software_is_the_last_resort() {
        for plan_fn in [gpu_first, opengl_first] {
            let (plan, _) = plan_fn(RendererChoice::Auto, &state(Some(Software), Some(Software)));
            assert_eq!(plan, RendererPlan { renderer: Software, fell_back_from: None });
        }
    }

    #[test]
    fn setting_overrides_auto_start() {
        let s = state(None, Some(Software));
        for plan_fn in [gpu_first, opengl_first] {
            assert_eq!(plan_fn(RendererChoice::Gpu, &s).0.renderer, Gpu);
            assert_eq!(plan_fn(RendererChoice::OpenGl, &s).0.renderer, OpenGl);
        }
    }

    #[test]
    fn a_chosen_renderer_falls_back_through_the_others_but_does_not_move_auto_start() {
        let (plan, new) = opengl_first(RendererChoice::Gpu, &state(Some(Gpu), None));
        assert_eq!(plan.renderer, OpenGl);
        assert_eq!(new.auto_start, None);
        let (plan, _) = gpu_first(RendererChoice::OpenGl, &state(Some(OpenGl), None));
        assert_eq!(plan.renderer, Gpu);
    }

    #[test]
    fn a_failure_outside_this_launchs_order_is_ignored() {
        // Auto has already stepped down to GPU on Windows, so OpenGL is no longer in its order.
        let (plan, _) = opengl_first(RendererChoice::Auto, &state(Some(OpenGl), Some(Gpu)));
        assert_eq!(plan, RendererPlan { renderer: Gpu, fell_back_from: None });
    }

    #[test]
    fn failures_always_move_down_the_order_and_end_on_software() {
        for chain in [GPU_FIRST, OPENGL_FIRST] {
            for choice in CHOICES {
                let (mut current, mut s) = plan_in(chain, choice, &LaunchState::default());
                let mut tried = vec![current.renderer];
                while let Some((next, next_state)) =
                    step_down_in(chain, choice, &s, current.renderer)
                {
                    assert!(!tried.contains(&next.renderer), "{choice:?} {tried:?}");
                    tried.push(next.renderer);
                    current = next;
                    s = next_state;
                }
                assert_eq!(current.renderer, Software);
                assert!(tried.len() <= 3);
            }
        }
    }

    #[test]
    fn step_down_in_auto_moves_auto_start() {
        let (_, s) = opengl_first(RendererChoice::Auto, &LaunchState::default());
        let (next, s) = step_down_in(OPENGL_FIRST, RendererChoice::Auto, &s, OpenGl).unwrap();
        assert_eq!(next.renderer, Gpu);
        assert_eq!(s, state(Some(Gpu), Some(Gpu)));
    }

    #[test]
    fn state_file_round_trip_and_first_frame() {
        let dir = std::env::temp_dir().join(format!("rgview-test-launch-{}", std::process::id()));
        let store = LaunchStateStore::new(&dir);
        assert_eq!(store.load(), LaunchState::default());
        let s = state(Some(Gpu), Some(OpenGl));
        store.save(&s).unwrap();
        assert_eq!(store.load(), s);
        store.mark_first_frame().unwrap();
        assert_eq!(store.load(), state(None, Some(OpenGl)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_exit_before_the_first_frame_does_not_fall_back() {
        let dir = std::env::temp_dir().join(format!("rgview-test-clean-{}", std::process::id()));
        let store = LaunchStateStore::new(&dir);
        let (first, s) = gpu_first(RendererChoice::Auto, &store.load());
        store.save(&s).unwrap();
        // Closed normally before any frame was drawn.
        store.mark_clean_exit().unwrap();
        let (next, _) = gpu_first(RendererChoice::Auto, &store.load());
        assert_eq!(next, first);
        assert_eq!(next.fell_back_from, None);
        // Killed or crashed before the first frame: no marker, so the next launch falls back.
        let (_, s) = gpu_first(RendererChoice::Auto, &store.load());
        store.save(&s).unwrap();
        let (next, _) = gpu_first(RendererChoice::Auto, &store.load());
        assert_eq!(next.renderer, OpenGl);
        let _ = fs::remove_dir_all(&dir);
    }
}
