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
//!
//! A letter (A arrow, B box, C circle, D draw, R redact) any time before the
//! pick is made arms a pen: the pick then stays open on what was picked, and
//! marks are placed on it the same way a region is, with two clicks or a drag.
//! Space takes the shot, a right click takes back the last mark. Without a
//! letter none of this happens.
//!
//! While Shift is held, a region's corners snap to the nearest edge of a
//! window shown on that monitor (or of the monitor) within [`SNAP`]
//! pixels, across and down on their own.
//!
//! The ruler measures between two points instead of picking: a drag or two
//! clicks set them, and the measurement stays up until Enter takes it, a press
//! starts another or Esc or a right click closes it. A press on its far end
//! picks that end up again, which also carries on a drag whose contact
//! dropped. Shift keeps it level, upright or square ([`straighten`]).

use crate::geom::{Desk, Rect, Window};
use crate::mark::{Mark, Tool};
use crate::ruler::straighten;
use serde::{Deserialize, Serialize};

/// How far a press moves before it is a drag, in logical pixels. A click on
/// a worn switch can move a little while it bounces.
pub const DRAG: i32 = 6;
/// How near an edge a corner must be to snap to it while Shift is held, in
/// logical pixels.
pub const SNAP: i32 = 12;
/// How far the pen moves before its line gets another point.
const STEP: i32 = 3;

/// The larger of how far apart two points are across and down.
fn apart(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.0).abs().max((a.1 - b.1).abs())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Region,
    Window,
    Monitor,
    Colour,
    Ruler,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Region => "region",
            Mode::Window => "window",
            Mode::Monitor => "monitor",
            Mode::Colour => "colour",
            Mode::Ruler => "ruler",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "region" => Some(Mode::Region),
            "window" => Some(Mode::Window),
            "monitor" | "screen" | "output" => Some(Mode::Monitor),
            "colour" | "color" => Some(Mode::Colour),
            "ruler" | "measure" => Some(Mode::Ruler),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Region => "Region",
            Mode::Window => "Window",
            Mode::Monitor => "Monitor",
            Mode::Colour => "Colour",
            Mode::Ruler => "Ruler",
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
    /// What was drawn on it, in layout coordinates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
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
    /// Space: the window under the pointer, or the shot once it is marked.
    SnapWindow,
    /// Enter: the thing under the pointer, or the region's second corner,
    /// or the shot while marking.
    Enter,
    /// A, B, C, D or R: what to draw with.
    Tool(Tool),
    /// A digit: that monitor, counting from the left.
    Number(usize),
    /// Shift went down (true) or up: a region's corners snap to edges, and
    /// the ruler keeps straight.
    Snap(bool),
}

/// A point moved to the nearest window or monitor edge within [`SNAP`],
/// across and down on their own. A corner is a pixel inside the shot, so a
/// window's right and bottom edges are its last column and row.
pub fn snap(desk: &Desk, (x, y): (i32, i32)) -> (i32, i32) {
    let Some(mon) = desk.monitor_at(x, y) else {
        return (x, y);
    };
    let mut xs = vec![mon.rect.x, mon.rect.right() - 1];
    let mut ys = vec![mon.rect.y, mon.rect.bottom() - 1];
    for w in desk
        .windows
        .iter()
        .filter(|w| w.pinned || mon.workspaces.contains(&w.workspace))
    {
        let r = w.rect.intersect(&mon.rect);
        if r.is_empty() {
            continue;
        }
        xs.extend([r.x, r.right() - 1]);
        ys.extend([r.y, r.bottom() - 1]);
    }
    let near = |v: i32, edges: &[i32]| {
        edges
            .iter()
            .copied()
            .filter(|e| (e - v).abs() <= SNAP)
            .min_by_key(|e| (e - v).abs())
            .unwrap_or(v)
    };
    (near(x, &xs), near(y, &ys))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Pending,
    Done(Box<Selection>),
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    at: (i32, i32),
    dragging: bool,
}

/// A mark whose first point is down.
#[derive(Debug, Clone, PartialEq)]
pub struct Placing {
    pub tool: Tool,
    /// The first click; for a drawn line, every point so far.
    pub points: Vec<(i32, i32)>,
    /// The pointer has left the first click, so a press near it (closing a
    /// loop) is not the switch bouncing.
    left: bool,
}

/// The last press or release that finished something. Until the pointer
/// leaves it, a press there is the switch bouncing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Settled {
    at: (i32, i32),
    /// It ended a dragged line, which the bounce carries on.
    line: bool,
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub desk: Desk,
    modes: Vec<Mode>,
    mode: Mode,
    first: Option<(i32, i32)>,
    held: Option<Held>,
    pointer: Option<(i32, i32)>,
    /// Marks can be drawn: a picture comes of this pick.
    pen: bool,
    tool: Option<Tool>,
    /// What was picked, while it is being marked.
    picked: Option<Selection>,
    marks: Vec<Mark>,
    placing: Option<Placing>,
    settled: Option<Settled>,
    /// Shift is held: region corners snap to edges, the ruler keeps straight.
    snapping: bool,
    /// The two ends of a finished measurement.
    ruled: Option<((i32, i32), (i32, i32))>,
    /// A far end picked up again stays here until the pointer is more than this
    /// far from the press.
    kept: Option<((i32, i32), i32)>,
    /// Where the pointer really is, before any snap.
    raw: Option<(i32, i32)>,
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
            pen: false,
            tool: None,
            picked: None,
            marks: vec![],
            placing: None,
            settled: None,
            snapping: false,
            ruled: None,
            kept: None,
            raw: None,
        }
    }

    /// Shift is held.
    pub fn snapping(&self) -> bool {
        self.snapping
    }

    /// Lets the letters draw on what is picked.
    pub fn with_pen(mut self, pen: bool) -> Picker {
        self.pen = pen && !matches!(self.mode, Mode::Colour | Mode::Ruler);
        self
    }

    pub fn has_pen(&self) -> bool {
        self.pen
    }

    /// The pen that is armed, or in hand while marking.
    pub fn tool(&self) -> Option<Tool> {
        self.tool
    }

    /// What was picked and is being marked.
    pub fn marking(&self) -> Option<&Selection> {
        self.picked.as_ref()
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    pub fn placing(&self) -> Option<&Placing> {
        self.placing.as_ref()
    }

    /// The mark being placed, as a click at the pointer would leave it.
    pub fn preview(&self) -> Option<Mark> {
        let p = self.placing.as_ref()?;
        self.mark_to(p, self.pointer?)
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

    /// The ruler's two ends: the finished measurement's, or the first and the
    /// pointer.
    pub fn ends(&self) -> Option<((i32, i32), (i32, i32))> {
        if self.mode != Mode::Ruler {
            return None;
        }
        self.ruled.or_else(|| Some((self.first?, self.pointer?)))
    }

    /// A measurement is finished and waits to be taken.
    pub fn ruled(&self) -> bool {
        self.ruled.is_some()
    }

    /// What would be taken now: the region so far, the window or the
    /// monitor under the pointer, what the ruler spans.
    pub fn hover(&self) -> Option<Rect> {
        if let Some(s) = &self.picked {
            return Some(s.rect);
        }
        if self.mode == Mode::Ruler {
            return self.ends().map(|(a, b)| Rect::from_corners(a, b));
        }
        let (x, y) = self.pointer?;
        match self.mode {
            Mode::Region => self.first.map(|f| Rect::from_corners(f, (x, y))),
            Mode::Window => self
                .desk
                .window_at(x, y)
                .map(|w| self.desk.visible(&w.rect)),
            Mode::Monitor => self.desk.monitor_at(x, y).map(|m| m.rect),
            Mode::Colour => Some(Rect::new(x, y, 1, 1)),
            Mode::Ruler => None,
        }
    }

    /// The window `hover` shows in window mode.
    pub fn hover_window(&self) -> Option<&Window> {
        let (x, y) = self.pointer?;
        (self.mode == Mode::Window)
            .then(|| self.desk.window_at(x, y))
            .flatten()
    }

    fn done(&mut self, mode: Mode, rect: Rect, window: Option<Window>) -> Outcome {
        let rect = self.desk.visible(&rect);
        if rect.is_empty() {
            return Outcome::Pending;
        }
        let monitor = self
            .desk
            .main_monitor(&rect)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        let sel = Selection {
            mode,
            rect,
            monitor,
            window,
            marks: vec![],
        };
        if self.tool.is_none() {
            return Outcome::Done(Box::new(sel));
        }
        // A pen is armed: stay, and draw on it.
        self.held = None;
        self.settled = self.pointer.map(|at| Settled { at, line: false });
        self.picked = Some(sel);
        Outcome::Pending
    }

    fn take_window(&mut self, x: i32, y: i32) -> Outcome {
        match self.desk.window_at(x, y).cloned() {
            Some(w) => self.done(Mode::Window, w.rect, Some(w)),
            None => Outcome::Pending,
        }
    }

    fn take_monitor(&mut self, x: i32, y: i32) -> Outcome {
        match self.desk.monitor_at(x, y).map(|m| m.rect) {
            Some(rect) => self.done(Mode::Monitor, rect, None),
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
            Mode::Ruler => Outcome::Pending,
        }
    }

    pub fn input(&mut self, i: Input) -> Outcome {
        if let Input::Snap(on) = i {
            self.snapping = on;
            // The corner under the pointer moves at once.
            if let Some(p) = self.raw
                && self.picked.is_none()
            {
                return self.input(Input::Motion(p.0, p.1));
            }
            return Outcome::Pending;
        }
        if let Input::Motion(x, y) | Input::Press(x, y) | Input::Release(x, y) = i {
            self.raw = Some((x, y));
        }
        if self.picked.is_some() {
            return self.draw(i);
        }
        if self.mode == Mode::Ruler {
            return self.rule(i);
        }
        let i = if self.snapping && self.mode == Mode::Region {
            let at = |p| snap(&self.desk, p);
            match i {
                Input::Motion(x, y) => {
                    let (x, y) = at((x, y));
                    Input::Motion(x, y)
                }
                Input::Press(x, y) => {
                    let (x, y) = at((x, y));
                    Input::Press(x, y)
                }
                Input::Release(x, y) => {
                    let (x, y) = at((x, y));
                    Input::Release(x, y)
                }
                other => other,
            }
        } else {
            i
        };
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
                match mons.get(n - 1).map(|m| m.rect) {
                    Some(rect) => self.done(Mode::Monitor, rect, None),
                    None => Outcome::Pending,
                }
            }
            Input::Tool(t) => {
                if self.pen {
                    self.tool = (self.tool != Some(t)).then_some(t);
                }
                Outcome::Pending
            }
            // Taken before the match.
            Input::Snap(_) => Outcome::Pending,
        }
    }

    /// Inputs while measuring.
    fn rule(&mut self, i: Input) -> Outcome {
        if let Input::Motion(x, y) | Input::Release(x, y) = i
            && let (Some((_, by)), Some(h)) = (self.kept, self.held)
            && apart(h.at, (x, y)) > by
        {
            self.kept = None;
        }
        // Where an end put down at a point goes.
        let far = |first: Option<(i32, i32)>, p| match first {
            Some(f) if self.snapping => straighten(f, p, &self.desk.bounds()),
            _ => p,
        };
        match i {
            Input::Motion(x, y) => {
                self.pointer = Some(match self.kept {
                    Some((to, _)) => to,
                    None => far(self.first, (x, y)),
                });
                if self.settled.is_some_and(|s| apart(s.at, (x, y)) > DRAG) {
                    self.settled = None;
                }
                if let Some(h) = &mut self.held
                    && apart(h.at, (x, y)) > DRAG
                {
                    h.dragging = true;
                }
            }
            Input::Press(x, y) => {
                let p = (x, y);
                if let Some((from, to)) = self.ruled.take() {
                    // Shift can leave the end away from where the pointer let
                    // go of it, and a bounce comes there.
                    let bounce = self.settled.take().is_some_and(|s| apart(s.at, p) <= DRAG);
                    if bounce || apart(to, p) <= DRAG {
                        // Its far end, picked up again. A bounce's jitter
                        // does not move it; a press on it later moves it by
                        // as little as a pixel.
                        self.first = Some(from);
                        self.kept = Some((to, if bounce { DRAG } else { 0 }));
                        self.pointer = Some(to);
                        self.held = Some(Held {
                            at: p,
                            dragging: true,
                        });
                        return Outcome::Pending;
                    }
                    self.first = None;
                }
                self.kept = None;
                let end = far(self.first, p);
                self.pointer = Some(end);
                match self.first {
                    None => {
                        self.first = Some(p);
                        self.held = Some(Held {
                            at: p,
                            dragging: false,
                        });
                    }
                    // The switch bouncing, as for a region.
                    Some(f) if apart(f, p) <= DRAG => {}
                    Some(f) => {
                        self.first = None;
                        self.held = None;
                        self.ruled = Some((f, end));
                        self.settled = Some(Settled { at: p, line: false });
                    }
                }
            }
            Input::Release(x, y) => {
                let end = match self.kept.take() {
                    Some((to, _)) => to,
                    None => far(self.first, (x, y)),
                };
                self.pointer = Some(end);
                if self.held.take().is_some_and(|h| h.dragging)
                    && let Some(f) = self.first.take()
                {
                    self.ruled = Some((f, end));
                    self.settled = Some(Settled {
                        at: (x, y),
                        line: false,
                    });
                }
            }
            Input::Enter => {
                // Not cut to the monitors: what is taken is what was shown.
                if let Some(rect) = self.hover() {
                    let monitor = self.desk.main_monitor(&rect);
                    return Outcome::Done(Box::new(Selection {
                        mode: Mode::Ruler,
                        rect,
                        monitor: monitor.map(|m| m.name.clone()).unwrap_or_default(),
                        window: None,
                        marks: vec![],
                    }));
                }
            }
            Input::Cancel | Input::Back => return Outcome::Cancelled,
            Input::NextMode(_)
            | Input::SnapWindow
            | Input::Tool(_)
            | Input::Number(_)
            | Input::Snap(_) => {}
        }
        Outcome::Pending
    }

    /// A point inside what is being marked.
    fn inside(&self, (x, y): (i32, i32)) -> (i32, i32) {
        match &self.picked {
            Some(s) if !s.rect.is_empty() => (
                x.clamp(s.rect.x, s.rect.right() - 1),
                y.clamp(s.rect.y, s.rect.bottom() - 1),
            ),
            _ => (x, y),
        }
    }

    /// The mark a second click at `p` makes, or `None` when it would be a
    /// speck: the switch bounced.
    fn mark_to(&self, placing: &Placing, p: (i32, i32)) -> Option<Mark> {
        let first = *placing.points.first()?;
        let far = apart(first, p) > DRAG;
        match placing.tool {
            Tool::Arrow => far.then_some(Mark::Arrow { from: first, to: p }),
            Tool::Box => far.then(|| Mark::rect_box(first, p)),
            Tool::Circle => far.then(|| Mark::circle(first, p)),
            Tool::Draw => (far || placing.left).then(|| {
                let mut points = placing.points.clone();
                if points.last() != Some(&p) {
                    points.push(p);
                }
                Mark::Draw(points)
            }),
            Tool::Redact => far.then(|| Mark::redact(first, p)),
        }
    }

    /// Puts down the mark being placed, if a click at `p` ends it.
    fn place(&mut self, p: (i32, i32), dragged: bool) {
        let Some(mark) = self.placing.as_ref().and_then(|pl| self.mark_to(pl, p)) else {
            return;
        };
        self.settled = Some(Settled {
            at: p,
            line: dragged && matches!(mark, Mark::Draw(_)),
        });
        self.marks.push(mark);
        self.placing = None;
    }

    fn finish(&mut self) -> Outcome {
        match self.picked.take() {
            Some(s) => Outcome::Done(Box::new(Selection {
                marks: std::mem::take(&mut self.marks),
                ..s
            })),
            None => Outcome::Pending,
        }
    }

    /// Inputs once something is picked and a pen is in hand.
    fn draw(&mut self, i: Input) -> Outcome {
        match i {
            Input::Motion(x, y) => {
                let p = self.inside((x, y));
                self.pointer = Some(p);
                if self.settled.is_some_and(|s| apart(s.at, p) > DRAG) {
                    self.settled = None;
                }
                if let Some(h) = &mut self.held
                    && apart(h.at, p) > DRAG
                {
                    h.dragging = true;
                }
                if let Some(pl) = &mut self.placing {
                    pl.left |= pl.points.first().is_some_and(|f| apart(*f, p) > DRAG);
                    if pl.tool == Tool::Draw
                        && pl.points.last().is_some_and(|l| apart(*l, p) >= STEP)
                    {
                        pl.points.push(p);
                    }
                }
            }
            Input::Press(x, y) => {
                let p = self.inside((x, y));
                self.pointer = Some(p);
                if self.placing.is_some() {
                    self.held = None;
                    self.place(p, false);
                } else if let Some(s) = self.settled.filter(|s| apart(s.at, p) <= DRAG) {
                    if s.line
                        && let Some(Mark::Draw(points)) =
                            self.marks.pop_if(|m| matches!(m, Mark::Draw(_)))
                    {
                        // The contact dropped mid-line: carry the line on.
                        self.placing = Some(Placing {
                            tool: Tool::Draw,
                            points,
                            left: true,
                        });
                        self.held = Some(Held {
                            at: p,
                            dragging: true,
                        });
                        self.settled = None;
                    }
                } else if let Some(tool) = self.tool {
                    self.placing = Some(Placing {
                        tool,
                        points: vec![p],
                        left: false,
                    });
                    self.held = Some(Held {
                        at: p,
                        dragging: false,
                    });
                }
            }
            Input::Release(x, y) => {
                let p = self.inside((x, y));
                self.pointer = Some(p);
                if self.held.take().is_some_and(|h| h.dragging) {
                    self.place(p, true);
                }
            }
            Input::Cancel => return Outcome::Cancelled,
            Input::Back => {
                self.held = None;
                self.settled = None;
                if self.placing.take().is_none() && self.marks.pop().is_none() {
                    // Nothing drawn: back to picking, the corner kept.
                    self.picked = None;
                }
            }
            Input::Tool(t) => {
                self.tool = Some(t);
                self.placing = None;
                self.held = None;
            }
            // Not on a bare shot: the Space that took the window may still
            // be bouncing.
            Input::SnapWindow if self.marks.is_empty() => {}
            Input::SnapWindow | Input::Enter => return self.finish(),
            Input::NextMode(_) | Input::Number(_) | Input::Snap(_) => {}
        }
        Outcome::Pending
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
            Outcome::Done(s) => *s,
            other => panic!("not done: {other:?}"),
        }
    }

    #[test]
    fn shift_snaps_corners_to_window_edges() {
        let d = desk();
        // kitty spans 2570..=3829 by 50..=1429 on DP-2.
        assert_eq!(snap(&d, (2575, 58)), (2570, 50));
        assert_eq!(snap(&d, (3822, 1436)), (3829, 1439));
        // Too far from any edge across; down meets pavucontrol's top.
        assert_eq!(snap(&d, (2700, 305)), (2700, 300));
        assert_eq!(snap(&d, (2700, 600)), (2700, 600));
        // The monitor's own edge, away from pavucontrol's bottom at y=699.
        assert_eq!(snap(&d, (2563, 800)), (2560, 800));
        // Off every monitor: as it is.
        assert_eq!(snap(&d, (9000, 9000)), (9000, 9000));

        let mut p = region();
        p.input(Input::Snap(true));
        assert!(p.snapping());
        p.input(Input::Press(2575, 58));
        p.input(Input::Release(2575, 58));
        p.input(Input::Motion(3822, 1420));
        assert_eq!(p.hover(), Some(Rect::new(2570, 50, 1260, 1380)));
        // Shift up: the corner follows the pointer again.
        p.input(Input::Snap(false));
        assert_eq!(p.hover(), Some(Rect::new(2570, 50, 1253, 1371)));
        p.input(Input::Snap(true));
        let s = done(p.input(Input::Press(3822, 1420)));
        assert_eq!(s.rect, Rect::new(2570, 50, 1260, 1380));

        // Other modes take what they take, Shift or not.
        let mut w = Picker::new(desk(), Mode::Window, &[]);
        w.input(Input::Snap(true));
        let s = done(w.input(Input::Press(2575, 58)));
        assert_eq!(s.window.unwrap().class, "kitty");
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

    /// A click: the pointer gets there, the switch closes and opens.
    fn click(p: &mut Picker, x: i32, y: i32) -> Outcome {
        p.input(Input::Motion(x, y));
        let o = p.input(Input::Press(x, y));
        if o != Outcome::Pending {
            return o;
        }
        p.input(Input::Release(x, y))
    }

    /// A 400 by 300 region picked with a pen in hand.
    fn marking(tool: Tool) -> Picker {
        let mut p = region().with_pen(true);
        click(&mut p, 100, 100);
        p.input(Input::Tool(tool));
        assert_eq!(click(&mut p, 499, 399), Outcome::Pending);
        assert_eq!(p.marking().unwrap().rect, Rect::new(100, 100, 400, 300));
        p
    }

    #[test]
    fn a_pen_changes_nothing_until_its_letter() {
        let mut p = region().with_pen(true);
        click(&mut p, 100, 100);
        assert_eq!(done(click(&mut p, 300, 250)).marks, vec![]);
        // Pressed twice, it is put away again.
        let mut p = region().with_pen(true);
        p.input(Input::Tool(Tool::Arrow));
        p.input(Input::Tool(Tool::Circle));
        assert_eq!(p.tool(), Some(Tool::Circle));
        p.input(Input::Tool(Tool::Circle));
        click(&mut p, 100, 100);
        assert!(matches!(click(&mut p, 300, 250), Outcome::Done(_)));
        // A pick that keeps no picture has no pen.
        let mut p = region();
        p.input(Input::Tool(Tool::Arrow));
        click(&mut p, 100, 100);
        assert!(matches!(click(&mut p, 300, 250), Outcome::Done(_)));
        assert!(
            !Picker::new(desk(), Mode::Colour, &[])
                .with_pen(true)
                .has_pen()
        );
    }

    #[test]
    fn an_arrow_and_a_circle_are_two_clicks_each() {
        let mut p = marking(Tool::Arrow);
        click(&mut p, 150, 150);
        p.input(Input::Motion(250, 200));
        let arrow = Mark::Arrow {
            from: (150, 150),
            to: (250, 200),
        };
        assert_eq!(p.preview(), Some(arrow.clone()));
        click(&mut p, 250, 200);
        p.input(Input::Tool(Tool::Circle));
        click(&mut p, 300, 220);
        click(&mut p, 260, 200);
        let s = done(p.input(Input::SnapWindow));
        assert_eq!(s.rect, Rect::new(100, 100, 400, 300));
        assert_eq!(s.mode, Mode::Region);
        assert_eq!(s.marks, vec![arrow, Mark::circle((260, 200), (300, 220))]);
    }

    #[test]
    fn a_bounce_places_nothing() {
        let mut p = marking(Tool::Arrow);
        // On the corner that was just clicked, then at the arrow's tail,
        // then at its tip.
        click(&mut p, 498, 398);
        assert_eq!(p.placing(), None);
        click(&mut p, 150, 150);
        click(&mut p, 152, 149);
        assert!(p.placing().is_some());
        click(&mut p, 250, 200);
        click(&mut p, 251, 200);
        assert_eq!((p.marks().len(), p.placing()), (1, None));
        // Having moved away and back, it is a click again.
        p.input(Input::Motion(300, 300));
        click(&mut p, 251, 200);
        assert!(p.placing().is_some());
    }

    #[test]
    fn a_line_is_drawn_between_two_clicks_and_can_close() {
        let mut p = marking(Tool::Draw);
        click(&mut p, 200, 200);
        for (x, y) in [(220, 200), (221, 200), (220, 230), (200, 230)] {
            p.input(Input::Motion(x, y));
        }
        click(&mut p, 201, 201);
        let points = vec![(200, 200), (220, 200), (220, 230), (200, 230), (201, 201)];
        assert_eq!(p.marks(), &[Mark::Draw(points)]);
    }

    #[test]
    fn marks_can_be_dragged() {
        let mut p = marking(Tool::Arrow);
        p.input(Input::Motion(150, 150));
        p.input(Input::Press(150, 150));
        p.input(Input::Motion(250, 200));
        p.input(Input::Release(250, 200));
        assert_eq!(p.marks().len(), 1);
        // A contact that drops mid-line carries on as the same line.
        p.input(Input::Tool(Tool::Draw));
        p.input(Input::Motion(200, 300));
        p.input(Input::Press(200, 300));
        p.input(Input::Motion(240, 300));
        p.input(Input::Release(241, 300));
        p.input(Input::Press(243, 300));
        p.input(Input::Motion(280, 300));
        p.input(Input::Release(280, 300));
        assert_eq!(p.marks().len(), 2);
        let Mark::Draw(line) = &p.marks()[1] else {
            panic!("{:?}", p.marks());
        };
        assert_eq!(line.first(), Some(&(200, 300)));
        assert_eq!(line.last(), Some(&(280, 300)));
        assert_eq!(p.placing(), None);
    }

    #[test]
    fn marks_stay_inside_what_was_picked() {
        let mut p = marking(Tool::Arrow);
        click(&mut p, 10, 150);
        click(&mut p, 2000, 1200);
        assert_eq!(
            p.marks(),
            &[Mark::Arrow {
                from: (100, 150),
                to: (499, 399)
            }]
        );
    }

    #[test]
    fn back_undoes_marks_then_the_corner() {
        let mut p = marking(Tool::Arrow);
        click(&mut p, 150, 150);
        click(&mut p, 250, 200);
        click(&mut p, 300, 300);
        p.input(Input::Back);
        assert_eq!((p.marks().len(), p.placing()), (1, None));
        p.input(Input::Back);
        assert!(p.marks().is_empty() && p.marking().is_some());
        p.input(Input::Back);
        assert!(p.marking().is_none());
        assert_eq!(p.first_corner(), Some((100, 100)));
        // The pen stays armed for the corner clicked next.
        assert_eq!(click(&mut p, 300, 300), Outcome::Pending);
        assert_eq!(p.marking().unwrap().rect, Rect::new(100, 100, 201, 201));
        assert_eq!(p.input(Input::Cancel), Outcome::Cancelled);
    }

    #[test]
    fn a_window_can_be_marked_and_enter_takes_it_bare() {
        let mut p = region().with_pen(true);
        p.input(Input::Tool(Tool::Circle));
        p.input(Input::Motion(2700, 200));
        assert_eq!(p.input(Input::SnapWindow), Outcome::Pending);
        // A second Space with nothing drawn is the key bouncing.
        assert_eq!(p.input(Input::SnapWindow), Outcome::Pending);
        let s = done(p.input(Input::Enter));
        assert_eq!(s.window.unwrap().class, "kitty");
        assert!(s.marks.is_empty());
        // Tab and digits are for picking, not for marking.
        let mut p = marking(Tool::Draw);
        p.input(Input::NextMode(false));
        assert_eq!(p.input(Input::Number(1)), Outcome::Pending);
        assert!(p.marking().is_some());
    }

    #[test]
    fn colour_takes_a_pixel() {
        let mut p = Picker::new(desk(), Mode::Colour, &[]);
        let s = done(p.input(Input::Press(7, 9)));
        assert_eq!(s.rect, Rect::new(7, 9, 1, 1));
        assert_eq!(p.modes(), &[Mode::Colour]);
    }

    fn ruler() -> Picker {
        Picker::new(desk(), Mode::Ruler, &[]).with_pen(true)
    }

    #[test]
    fn a_measurement_stays_until_it_is_taken() {
        let mut p = ruler();
        assert_eq!(p.input(Input::Enter), Outcome::Pending);
        p.input(Input::Press(100, 100));
        p.input(Input::Motion(299, 249));
        assert_eq!(p.input(Input::Release(299, 249)), Outcome::Pending);
        assert!(p.ruled());
        // The pointer leaves; the measurement does not follow, Shift or not.
        p.input(Input::Motion(900, 900));
        p.input(Input::Snap(true));
        p.input(Input::Snap(false));
        assert_eq!(p.hover(), Some(Rect::new(100, 100, 200, 150)));
        // Two clicks measure again; the first one's bounce is no second end.
        click(&mut p, 500, 500);
        click(&mut p, 501, 500);
        assert!(!p.ruled());
        click(&mut p, 400, 520);
        let s = done(p.input(Input::Enter));
        assert_eq!(
            (s.mode, s.rect),
            (Mode::Ruler, Rect::new(400, 500, 101, 21))
        );
        assert_eq!(s.monitor, "DP-3");
        // Too close for a second click: Enter takes it where it is.
        let mut p = ruler();
        click(&mut p, 10, 10);
        p.input(Input::Motion(12, 10));
        assert_eq!(done(p.input(Input::Enter)).rect, Rect::new(10, 10, 3, 1));
        for close in [Input::Back, Input::Cancel] {
            let mut p = ruler();
            click(&mut p, 10, 10);
            click(&mut p, 90, 90);
            assert_eq!(p.input(close), Outcome::Cancelled);
        }
    }

    #[test]
    fn a_measurements_end_is_picked_up_again() {
        let mut p = ruler();
        p.input(Input::Press(100, 100));
        p.input(Input::Motion(200, 200));
        // The contact drops mid-drag and closes again.
        p.input(Input::Release(200, 200));
        p.input(Input::Press(203, 201));
        assert!(!p.ruled());
        p.input(Input::Motion(399, 299));
        p.input(Input::Release(399, 299));
        assert_eq!(p.ends(), Some(((100, 100), (399, 299))));
        // Left and come back to, it moves by a pixel.
        p.input(Input::Motion(600, 600));
        p.input(Input::Press(399, 299));
        p.input(Input::Motion(400, 299));
        p.input(Input::Release(400, 299));
        assert_eq!(p.hover(), Some(Rect::new(100, 100, 301, 200)));
    }

    #[test]
    fn shift_keeps_the_ruler_straight() {
        let mut p = ruler();
        p.input(Input::Snap(true));
        // The start goes where it is pressed, not to a window's edge.
        p.input(Input::Press(2575, 58));
        p.input(Input::Motion(2674, 70));
        assert_eq!(p.hover(), Some(Rect::new(2575, 58, 100, 1)));
        p.input(Input::Snap(false));
        assert_eq!(p.hover(), Some(Rect::new(2575, 58, 100, 13)));
        p.input(Input::Snap(true));
        p.input(Input::Release(2674, 120));
        let square = Some(Rect::new(2575, 58, 100, 100));
        assert_eq!(p.hover(), square);
        // A bounce where the button was let go, away from the square's
        // corner, does not start another.
        p.input(Input::Press(2674, 120));
        p.input(Input::Release(2674, 120));
        assert_eq!(p.hover(), square);
        // Nor does it move the corner when Shift comes up during it, or
        // came up before, or the hand shakes a little.
        p.input(Input::Press(2674, 120));
        p.input(Input::Snap(false));
        p.input(Input::Motion(2675, 122));
        p.input(Input::Release(2676, 122));
        assert_eq!(p.hover(), square);
        // Once the pointer has left, a press there does.
        p.input(Input::Motion(2800, 300));
        p.input(Input::Press(2674, 120));
        assert_eq!(p.hover(), Some(Rect::new(2674, 120, 1, 1)));
    }

    #[test]
    fn box_and_redact_place_marks() {
        let mut p = marking(Tool::Box);
        click(&mut p, 120, 130);
        click(&mut p, 180, 170);
        p.input(Input::Tool(Tool::Redact));
        click(&mut p, 200, 150);
        click(&mut p, 260, 190);
        let s = done(p.input(Input::SnapWindow));
        assert_eq!(
            s.marks,
            vec![
                Mark::rect_box((120, 130), (180, 170)),
                Mark::redact((200, 150), (260, 190)),
            ]
        );
    }
}
