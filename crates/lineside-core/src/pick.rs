//! The picker's rules, apart from any drawing: what a click, a release, a
//! move or a key does in each mode, and when a pick is done.
//!
//! A region takes two clicks, one on each corner, because a press held
//! through a drag is what a worn mouse switch drops. A drag still works for
//! a mouse whose switch can hold it: a press that moves more than
//! [`DRAG`] pixels before it is released is a drag, and the release ends it.
//! A window or a monitor takes one click. Space takes the window under the
//! pointer from any mode, Tab steps to the next mode, a right click takes
//! back the first corner (or cancels when there is none), Esc cancels.

use crate::geom::{Desk, Rect, Window};
use serde::{Deserialize, Serialize};

/// How far a press moves before it is a drag, in logical pixels. A click on
/// a worn switch can move a little while it bounces.
pub const DRAG: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Region,
    Window,
    Monitor,
    Colour,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Region => "region",
            Mode::Window => "window",
            Mode::Monitor => "monitor",
            Mode::Colour => "colour",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "region" => Some(Mode::Region),
            "window" => Some(Mode::Window),
            "monitor" | "screen" | "output" => Some(Mode::Monitor),
            "colour" | "color" => Some(Mode::Colour),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Region => "Region",
            Mode::Window => "Window",
            Mode::Monitor => "Monitor",
            Mode::Colour => "Colour",
        }
    }
}

/// What the user picked, in layout coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub mode: Mode,
    pub rect: Rect,
    /// The monitor it sits on (most of it, for a region across two).
    pub monitor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Window>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Motion(i32, i32),
    Press(i32, i32),
    Release(i32, i32),
    /// Esc.
    Cancel,
    /// A right click or Backspace.
    Back,
    /// Tab (or Shift+Tab, backwards).
    NextMode(bool),
    /// Space: the window under the pointer.
    SnapWindow,
    /// Enter: the thing under the pointer, or the region's second corner.
    Enter,
    /// A digit: that monitor, counting from the left.
    Number(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Pending,
    Done(Selection),
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    at: (i32, i32),
    dragging: bool,
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub desk: Desk,
    modes: Vec<Mode>,
    mode: Mode,
    first: Option<(i32, i32)>,
    held: Option<Held>,
    pointer: Option<(i32, i32)>,
}

impl Picker {
    /// `modes` are the ones Tab steps through, `start` first. An empty list
    /// allows `start` alone.
    pub fn new(desk: Desk, start: Mode, modes: &[Mode]) -> Picker {
        let mut modes = modes.to_vec();
        if !modes.contains(&start) {
            modes.insert(0, start);
        }
        Picker {
            desk,
            modes,
            mode: start,
            first: None,
            held: None,
            pointer: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn modes(&self) -> &[Mode] {
        &self.modes
    }

    pub fn pointer(&self) -> Option<(i32, i32)> {
        self.pointer
    }

    pub fn first_corner(&self) -> Option<(i32, i32)> {
        self.first
    }

    /// What would be taken now: the region so far, the window or the
    /// monitor under the pointer.
    pub fn hover(&self) -> Option<Rect> {
        let (x, y) = self.pointer?;
        match self.mode {
            Mode::Region => self.first.map(|f| Rect::from_corners(f, (x, y))),
            Mode::Window => self
                .desk
                .window_at(x, y)
                .map(|w| self.desk.visible(&w.rect)),
            Mode::Monitor => self.desk.monitor_at(x, y).map(|m| m.rect),
            Mode::Colour => Some(Rect::new(x, y, 1, 1)),
        }
    }

    /// The window `hover` shows in window mode.
    pub fn hover_window(&self) -> Option<&Window> {
        let (x, y) = self.pointer?;
        (self.mode == Mode::Window)
            .then(|| self.desk.window_at(x, y))
            .flatten()
    }

    fn done(&self, mode: Mode, rect: Rect, window: Option<Window>) -> Outcome {
        let rect = self.desk.visible(&rect);
        if rect.is_empty() {
            return Outcome::Pending;
        }
        let monitor = self
            .desk
            .main_monitor(&rect)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        Outcome::Done(Selection {
            mode,
            rect,
            monitor,
            window,
        })
    }

    fn take_window(&self, x: i32, y: i32) -> Outcome {
        match self.desk.window_at(x, y) {
            Some(w) => self.done(Mode::Window, w.rect, Some(w.clone())),
            None => Outcome::Pending,
        }
    }

    fn take_monitor(&self, x: i32, y: i32) -> Outcome {
        match self.desk.monitor_at(x, y) {
            Some(m) => self.done(Mode::Monitor, m.rect, None),
            None => Outcome::Pending,
        }
    }

    /// Takes whatever the mode takes at a point.
    fn take(&mut self, x: i32, y: i32) -> Outcome {
        match self.mode {
            Mode::Region => match self.first {
                None => {
                    self.first = Some((x, y));
                    Outcome::Pending
                }
                Some(f) => self.done(Mode::Region, Rect::from_corners(f, (x, y)), None),
            },
            Mode::Window => self.take_window(x, y),
            Mode::Monitor => self.take_monitor(x, y),
            Mode::Colour => self.done(Mode::Colour, Rect::new(x, y, 1, 1), None),
        }
    }

    pub fn input(&mut self, i: Input) -> Outcome {
        match i {
            Input::Motion(x, y) => {
                self.pointer = Some((x, y));
                if let Some(h) = &mut self.held
                    && ((x - h.at.0).abs() > DRAG || (y - h.at.1).abs() > DRAG)
                {
                    h.dragging = true;
                }
                Outcome::Pending
            }
            Input::Press(x, y) => {
                self.pointer = Some((x, y));
                if self.mode != Mode::Region {
                    return self.take(x, y);
                }
                match self.first {
                    None => {
                        self.first = Some((x, y));
                        self.held = Some(Held {
                            at: (x, y),
                            dragging: false,
                        });
                        Outcome::Pending
                    }
                    // A second press on the first corner is the switch
                    // bouncing, not a 1 by 1 region.
                    Some(f) if (x - f.0).abs() <= DRAG && (y - f.1).abs() <= DRAG => {
                        Outcome::Pending
                    }
                    Some(_) => {
                        self.held = None;
                        self.take(x, y)
                    }
                }
            }
            Input::Release(x, y) => {
                self.pointer = Some((x, y));
                match self.held.take() {
                    Some(h) if h.dragging => self.take(x, y),
                    _ => Outcome::Pending,
                }
            }
            Input::Cancel => Outcome::Cancelled,
            Input::Back => {
                self.held = None;
                if self.first.take().is_some() {
                    Outcome::Pending
                } else {
                    Outcome::Cancelled
                }
            }
            Input::NextMode(back) => {
                self.first = None;
                self.held = None;
                let i = self.modes.iter().position(|m| *m == self.mode).unwrap_or(0);
                let n = self.modes.len();
                let next = if back { (i + n - 1) % n } else { (i + 1) % n };
                self.mode = self.modes[next];
                Outcome::Pending
            }
            Input::SnapWindow => {
                let Some((x, y)) = self.pointer else {
                    return Outcome::Pending;
                };
                if !self.modes.contains(&Mode::Window) && self.mode != Mode::Region {
                    return Outcome::Pending;
                }
                self.take_window(x, y)
            }
            Input::Enter => match self.pointer {
                Some((x, y)) if self.mode != Mode::Region || self.first.is_some() => {
                    self.take(x, y)
                }
                _ => Outcome::Pending,
            },
            Input::Number(n) => {
                if self.mode != Mode::Monitor || n == 0 {
                    return Outcome::Pending;
                }
                let mut mons: Vec<&crate::geom::Monitor> = self.desk.monitors.iter().collect();
                mons.sort_by_key(|m| (m.rect.x, m.rect.y));
                match mons.get(n - 1) {
                    Some(m) => self.done(Mode::Monitor, m.rect, None),
                    None => Outcome::Pending,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::tests::desk;

    fn region() -> Picker {
        Picker::new(
            desk(),
            Mode::Region,
            &[Mode::Region, Mode::Window, Mode::Monitor],
        )
    }

    fn done(o: Outcome) -> Selection {
        match o {
            Outcome::Done(s) => s,
            other => panic!("not done: {other:?}"),
        }
    }

    #[test]
    fn two_clicks_make_a_region() {
        let mut p = region();
        assert_eq!(p.input(Input::Press(100, 100)), Outcome::Pending);
        assert_eq!(p.input(Input::Release(101, 100)), Outcome::Pending);
        p.input(Input::Motion(300, 250));
        assert_eq!(p.hover(), Some(Rect::new(100, 100, 201, 151)));
        let s = done(p.input(Input::Press(300, 250)));
        assert_eq!(s.rect, Rect::new(100, 100, 201, 151));
        assert_eq!(s.mode, Mode::Region);
        assert_eq!(s.monitor, "DP-3");
    }

    #[test]
    fn a_bounce_is_not_the_second_corner() {
        let mut p = region();
        p.input(Input::Press(100, 100));
        p.input(Input::Release(100, 100));
        // The worn switch lets go and closes again on the same spot.
        assert_eq!(p.input(Input::Press(102, 99)), Outcome::Pending);
        assert_eq!(p.input(Input::Release(102, 99)), Outcome::Pending);
        assert!(matches!(p.input(Input::Press(400, 400)), Outcome::Done(_)));
    }

    #[test]
    fn a_drag_still_works() {
        let mut p = region();
        p.input(Input::Press(10, 10));
        p.input(Input::Motion(60, 40));
        let s = done(p.input(Input::Release(60, 40)));
        assert_eq!(s.rect, Rect::new(10, 10, 51, 31));
    }

    #[test]
    fn a_dropped_contact_mid_drag_finishes_it() {
        // This is why two clicks are the default: the release ends a drag
        // wherever it happens.
        let mut p = region();
        p.input(Input::Press(10, 10));
        p.input(Input::Motion(40, 40));
        assert!(matches!(p.input(Input::Release(40, 40)), Outcome::Done(_)));
    }

    #[test]
    fn right_click_takes_back_then_cancels() {
        let mut p = region();
        p.input(Input::Press(10, 10));
        p.input(Input::Release(10, 10));
        assert_eq!(p.input(Input::Back), Outcome::Pending);
        assert_eq!(p.first_corner(), None);
        assert_eq!(p.input(Input::Back), Outcome::Cancelled);
        assert_eq!(region().input(Input::Cancel), Outcome::Cancelled);
    }

    #[test]
    fn regions_across_monitors_and_off_the_desk() {
        let mut p = region();
        p.input(Input::Press(2400, 100));
        p.input(Input::Release(2400, 100));
        let s = done(p.input(Input::Press(3000, 200)));
        assert_eq!(s.rect, Rect::new(2400, 100, 601, 101));
        assert_eq!(s.monitor, "DP-2");
    }

    #[test]
    fn window_and_monitor_take_one_click() {
        let mut p = region();
        p.input(Input::NextMode(false));
        assert_eq!(p.mode(), Mode::Window);
        p.input(Input::Motion(3100, 400));
        assert_eq!(p.hover_window().unwrap().class, "pavucontrol");
        let s = done(p.input(Input::Press(3100, 400)));
        assert_eq!(s.window.unwrap().class, "pavucontrol");
        assert_eq!(s.rect, Rect::new(3000, 300, 600, 400));

        let mut p = region();
        p.input(Input::NextMode(true));
        assert_eq!(p.mode(), Mode::Monitor);
        let s = done(p.input(Input::Press(10, 10)));
        assert_eq!(
            (s.monitor.as_str(), s.rect),
            ("DP-3", Rect::new(0, 0, 2560, 1440))
        );
        let mut p = Picker::new(desk(), Mode::Monitor, &[]);
        assert_eq!(done(p.input(Input::Number(2))).monitor, "DP-2");
        assert_eq!(p.input(Input::Number(3)), Outcome::Pending);
    }

    #[test]
    fn space_snaps_to_the_window_and_tab_forgets_the_corner() {
        let mut p = region();
        p.input(Input::Press(2600, 100));
        p.input(Input::Release(2600, 100));
        p.input(Input::Motion(2700, 200));
        let s = done(p.input(Input::SnapWindow));
        assert_eq!(s.window.unwrap().class, "kitty");
        let mut p = region();
        p.input(Input::Press(5, 5));
        p.input(Input::NextMode(false));
        assert_eq!(p.first_corner(), None);
        // Nothing under the pointer in the gap above the windows.
        p.input(Input::Motion(2565, 10));
        assert_eq!(p.input(Input::Enter), Outcome::Pending);
    }

    #[test]
    fn colour_takes_a_pixel() {
        let mut p = Picker::new(desk(), Mode::Colour, &[]);
        let s = done(p.input(Input::Press(7, 9)));
        assert_eq!(s.rect, Rect::new(7, 9, 1, 1));
        assert_eq!(p.modes(), &[Mode::Colour]);
    }
}
