//! What the ruler says about two points on the screen: the size of the
//! rectangle they span, its diagonal, its shape and where it sits.
//!
//! Sizes are layout (logical) pixels, like every other coordinate the picker
//! shows, and both end pixels count. On a scaled monitor the size in the
//! monitor's own pixels is given too.

use crate::geom::{Desk, Rect};
use serde::{Deserialize, Serialize};

/// The largest term a ratio is written with (`16:9`); past it, `1.37:1`.
const TERM: i32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Measure {
    /// What was measured, in layout pixels.
    pub rect: Rect,
    /// The scale of the monitor most of it is on.
    pub scale: f64,
    /// Its width and height in that monitor's own pixels.
    pub pixels: (i32, i32),
}

/// Where Shift puts the far end of a measurement: level with the start,
/// straight above or below it, or a square's corner, whichever the pointer
/// is nearest to. A square stays inside `bounds`, which hold both points.
pub fn straighten(from: (i32, i32), to: (i32, i32), bounds: &Rect) -> (i32, i32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let (w, h) = (dx.abs(), dy.abs());
    // 2 in 5 is 21.8 degrees, about halfway to the diagonal.
    if h * 5 < w * 2 {
        return (to.0, from.1);
    }
    if w * 5 < h * 2 {
        return (from.0, to.1);
    }
    let room = |at: i32, d: i32, low: i32, high: i32| if d < 0 { at - low } else { high - 1 - at };
    let side = w
        .max(h)
        .min(room(from.0, dx, bounds.x, bounds.right()))
        .min(room(from.1, dy, bounds.y, bounds.bottom()));
    (from.0 + side * dx.signum(), from.1 + side * dy.signum())
}

impl Measure {
    pub fn of(desk: &Desk, rect: Rect) -> Measure {
        let monitor = desk.main_monitor(&rect);
        let scale = monitor.map_or(1.0, |m| m.scale);
        let (x, y) = monitor.map_or((0, 0), |m| (m.rect.x, m.rect.y));
        // Each edge is rounded, not the size: it is what lies between two
        // edges of the monitor's own pixels.
        let edge = |v: i32, origin: i32| (f64::from(v - origin) * scale).round() as i32;
        Measure {
            rect,
            scale,
            pixels: (
                edge(rect.right(), x) - edge(rect.x, x),
                edge(rect.bottom(), y) - edge(rect.y, y),
            ),
        }
    }

    /// `WxH`, what is copied.
    pub fn size(&self) -> String {
        format!("{}x{}", self.rect.w, self.rect.h)
    }

    /// Corner to corner; a line one pixel thick is as long as its long side.
    pub fn diagonal(&self) -> f64 {
        let (w, h) = (self.rect.w, self.rect.h);
        if w == 1 || h == 1 {
            f64::from(w.max(h))
        } else {
            f64::from(w).hypot(f64::from(h))
        }
    }

    /// `16:9`, or `1.37:1` (`1:1.37` when it stands up) for sizes that do
    /// not reduce to small numbers.
    pub fn ratio(&self) -> String {
        let (w, h) = (self.rect.w.max(1), self.rect.h.max(1));
        let (mut a, mut b) = (w, h);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let (rw, rh) = (w / a, h / a);
        if rw.max(rh) <= TERM || rw.min(rh) == 1 {
            format!("{rw}:{rh}")
        } else if w > h {
            format!("{:.2}:1", f64::from(w) / f64::from(h))
        } else {
            format!("1:{:.2}", f64::from(h) / f64::from(w))
        }
    }

    /// The size on a scaled monitor's own pixels, and its scale: `None` where
    /// that is the same thing.
    pub fn physical(&self) -> Option<String> {
        ((self.scale - 1.0).abs() > 0.005).then(|| {
            format!(
                "{} \u{d7} {} px at {}x",
                self.pixels.0,
                self.pixels.1,
                (self.scale * 100.0).round() / 100.0
            )
        })
    }

    /// Everything in one line, starting with the size that is copied.
    pub fn describe(&self) -> String {
        let mut out = format!(
            "{} px \u{b7} diagonal {:.1} px \u{b7} {} \u{b7} at ({}, {})",
            self.size(),
            self.diagonal(),
            self.ratio(),
            self.rect.x,
            self.rect.y
        );
        if let Some(p) = self.physical() {
            out.push_str(&format!(" \u{b7} on screen {p}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::tests::desk;

    fn sized(w: i32, h: i32) -> Measure {
        Measure::of(&desk(), Rect::new(0, 0, w, h))
    }

    #[test]
    fn sizes_shapes_and_lengths() {
        let m = Measure::of(&desk(), Rect::from_corners((100, 200), (1379, 919)));
        assert_eq!(m.size(), "1280x720");
        assert_eq!(
            m.describe(),
            "1280x720 px \u{b7} diagonal 1468.6 px \u{b7} 16:9 \u{b7} at (100, 200)"
        );
        for (w, h, ratio) in [
            (1000, 1000, "1:1"),
            (1001, 1000, "1.00:1"),
            (3440, 1440, "2.39:1"),
            (769, 1367, "1:1.78"),
            (1, 1, "1:1"),
            (250, 1, "250:1"),
        ] {
            assert_eq!(sized(w, h).ratio(), ratio, "{w}x{h}");
        }
        assert_eq!(sized(250, 1).diagonal(), 250.0);
        assert_eq!(sized(1, 40).diagonal(), 40.0);
        assert_eq!(sized(30, 40).diagonal(), 50.0);
    }

    #[test]
    fn a_scaled_monitor_gives_both_sizes() {
        let mut d = desk();
        d.monitors[0].scale = 1.5;
        // DP-2 starts at 2560: 3 to 6 px from its edge is 4.5 to 9 of its
        // own, so 5 to 9 whole ones.
        let m = Measure::of(&d, Rect::new(2563, 0, 3, 10));
        assert_eq!((m.size().as_str(), m.pixels), ("3x10", (4, 15)));
        assert!(m.describe().ends_with("on screen 4 \u{d7} 15 px at 1.5x"));
        // The other monitor is not scaled.
        assert_eq!(Measure::of(&d, Rect::new(0, 0, 3, 10)).physical(), None);
    }

    #[test]
    fn shift_makes_it_level_upright_or_square() {
        let b = Rect::new(0, 0, 2560, 1440);
        let from = (1000, 1000);
        for (to, want) in [
            ((1200, 1030), (1200, 1000)),
            ((800, 970), (800, 1000)),
            ((1020, 700), (1000, 700)),
            ((1100, 1080), (1100, 1100)),
            ((940, 900), (900, 900)),
            ((1100, 940), (1100, 900)),
            ((1000, 1000), (1000, 1000)),
            // No room below for 700, so the square stops at the edge.
            ((1700, 1430), (1439, 1439)),
        ] {
            assert_eq!(straighten(from, to, &b), want, "{to:?}");
        }
    }
}
