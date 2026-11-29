// SPDX-License-Identifier: GPL-3.0-or-later
//! Mouse click actions (spec 5.3): turns button presses and releases on the image into clicks
//! of the six bindable buttons.
//!
//! - PRO-MOUSE-02: a click counts only if the pointer moved less than 4 px since the button
//!   went down, so dragging to pan never fires a binding.
//! - PRO-MOUSE-03: when the left double-click is bound, a left click waits for the OS
//!   double-click time before firing, in case a second click follows; otherwise it fires at
//!   once.

use std::time::{Duration, Instant};

use rgview_core::settings::MouseButton;

/// PRO-MOUSE-02, in logical pixels.
pub const CLICK_SLOP: f32 = 4.0;

/// A physical mouse button, as the image area reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    /// The numbers the Slint canvas sends: 0 left, 1 right, 2 middle, 3 back, 4 forward.
    pub fn from_index(i: i32) -> Option<Button> {
        Some(match i {
            0 => Button::Left,
            1 => Button::Right,
            2 => Button::Middle,
            3 => Button::Back,
            4 => Button::Forward,
            _ => return None,
        })
    }
}

/// What a release means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Not a click (the pointer moved), or nothing to do yet.
    None,
    /// Run the binding for this button now.
    Fire(MouseButton),
    /// A left click that may become a double-click: call [`ClickTracker::pending_expired`]
    /// after [`ClickTracker::double_click_time`].
    Pending,
}

#[derive(Debug)]
pub struct ClickTracker {
    double_click_time: Duration,
    /// The button held down, where it went down, and whether it has moved too far since.
    press: Option<(Button, f32, f32, bool)>,
    /// A left click waiting to see whether a second one follows.
    pending: Option<(Instant, f32, f32)>,
}

impl ClickTracker {
    pub fn new(double_click_time: Duration) -> Self {
        ClickTracker { double_click_time, press: None, pending: None }
    }

    pub fn double_click_time(&self) -> Duration {
        self.double_click_time
    }

    pub fn pressed(&mut self, button: Button, x: f32, y: f32) {
        self.press = Some((button, x, y, false));
    }

    /// The pointer moved while a button is down.
    pub fn moved(&mut self, x: f32, y: f32) {
        if let Some((_, px, py, far)) = &mut self.press
            && (x - *px).hypot(y - *py) >= CLICK_SLOP
        {
            *far = true;
        }
    }

    /// A button came up at (`x`, `y`). `double_bound`: the left double-click has a binding.
    pub fn released(
        &mut self,
        button: Button,
        x: f32,
        y: f32,
        now: Instant,
        double_bound: bool,
    ) -> Click {
        self.moved(x, y);
        let Some((down, _, _, far)) = self.press.take() else { return Click::None };
        if down != button || far {
            self.pending = None;
            return Click::None;
        }
        let mouse_button = match button {
            Button::Left => {
                if !double_bound {
                    return Click::Fire(MouseButton::LeftClick);
                }
                if let Some((at, px, py)) = self.pending.take()
                    && now.duration_since(at) <= self.double_click_time
                    && (x - px).hypot(y - py) < CLICK_SLOP
                {
                    return Click::Fire(MouseButton::LeftDoubleClick);
                }
                self.pending = Some((now, x, y));
                return Click::Pending;
            }
            Button::Right => MouseButton::RightClick,
            Button::Middle => MouseButton::WheelClick,
            Button::Back => MouseButton::XButton1,
            Button::Forward => MouseButton::XButton2,
        };
        Click::Fire(mouse_button)
    }

    /// The double-click time has passed since a pending left click: it was a single click,
    /// unless a second click already turned it into a double-click.
    pub fn pending_expired(&mut self, now: Instant) -> Click {
        match self.pending {
            Some((at, _, _)) if now.duration_since(at) >= self.double_click_time => {
                self.pending = None;
                Click::Fire(MouseButton::LeftClick)
            }
            _ => Click::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOUBLE: Duration = Duration::from_millis(500);

    fn click(t: &mut ClickTracker, b: Button, x: f32, at: Instant, double: bool) -> Click {
        t.pressed(b, x, 10.0);
        t.released(b, x, 10.0, at, double)
    }

    #[test]
    fn dragging_never_clicks() {
        // PRO-MOUSE-02: 4 px or more is a drag, even if the pointer comes back.
        let mut t = ClickTracker::new(DOUBLE);
        let now = Instant::now();
        t.pressed(Button::Back, 10.0, 10.0);
        assert_eq!(t.released(Button::Back, 14.0, 10.0, now, false), Click::None);
        t.pressed(Button::Left, 10.0, 10.0);
        t.moved(30.0, 10.0);
        assert_eq!(t.released(Button::Left, 10.0, 10.0, now, false), Click::None);
        // Under 4 px is still a click.
        t.pressed(Button::Back, 10.0, 10.0);
        assert_eq!(
            t.released(Button::Back, 12.0, 12.0, now, false),
            Click::Fire(MouseButton::XButton1)
        );
    }

    #[test]
    fn buttons_map_to_the_six_bindings() {
        let mut t = ClickTracker::new(DOUBLE);
        let now = Instant::now();
        for (b, m) in [
            (Button::Right, MouseButton::RightClick),
            (Button::Middle, MouseButton::WheelClick),
            (Button::Back, MouseButton::XButton1),
            (Button::Forward, MouseButton::XButton2),
        ] {
            assert_eq!(click(&mut t, b, 5.0, now, true), Click::Fire(m));
        }
    }

    #[test]
    fn left_click_fires_at_once_without_a_double_click_binding() {
        let mut t = ClickTracker::new(DOUBLE);
        let now = Instant::now();
        assert_eq!(
            click(&mut t, Button::Left, 5.0, now, false),
            Click::Fire(MouseButton::LeftClick)
        );
    }

    #[test]
    fn left_click_waits_for_a_possible_double_click() {
        // PRO-MOUSE-03.
        let mut t = ClickTracker::new(DOUBLE);
        let start = Instant::now();
        assert_eq!(click(&mut t, Button::Left, 5.0, start, true), Click::Pending);
        let second = start + Duration::from_millis(200);
        assert_eq!(
            click(&mut t, Button::Left, 6.0, second, true),
            Click::Fire(MouseButton::LeftDoubleClick)
        );
        // The first click's timer then finds nothing to do.
        assert_eq!(t.pending_expired(start + DOUBLE), Click::None);

        // A lone click fires as a single click once the time is up.
        let later = start + Duration::from_secs(5);
        assert_eq!(click(&mut t, Button::Left, 5.0, later, true), Click::Pending);
        assert_eq!(t.pending_expired(later + Duration::from_millis(100)), Click::None, "too soon");
        assert_eq!(t.pending_expired(later + DOUBLE), Click::Fire(MouseButton::LeftClick));
    }

    #[test]
    fn two_slow_clicks_are_two_single_clicks() {
        let mut t = ClickTracker::new(DOUBLE);
        let start = Instant::now();
        assert_eq!(click(&mut t, Button::Left, 5.0, start, true), Click::Pending);
        assert_eq!(t.pending_expired(start + DOUBLE), Click::Fire(MouseButton::LeftClick));
        let second = start + DOUBLE + Duration::from_millis(50);
        assert_eq!(click(&mut t, Button::Left, 5.0, second, true), Click::Pending);
    }
}
