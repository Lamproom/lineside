//! Marks: the arrows, circles and free lines drawn on a shot while it is
//! taken. A mark is a few points. [`strokes`] turns it into lines, which
//! the picker draws over the frozen screen and [`paint`] draws into the
//! picture, so what you see is what is kept.

use crate::frame::Image;
use crate::geom::Rect;
use bar_anchor::palette::Rgb;
use serde::{Deserialize, Serialize};

/// The line's width and the dark edge's, in logical pixels. The edge keeps
/// the line readable on a page of its own colour.
pub const WIDTH: f64 = 5.0;
pub const EDGE_WIDTH: f64 = 8.5;
/// The line's colour unless the config has another.
pub const INK: Rgb = (0xff, 0x5a, 0x4f);
pub const EDGE: Rgb = (0x14, 0x17, 0x1b);
pub const EDGE_ALPHA: f64 = 0.6;
/// The longest an arrow's head gets and how wide it opens, in radians each
/// side.
const HEAD: f64 = 24.0;
const HEAD_ANGLE: f64 = 0.52;

/// What the next mark is, by its letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Arrow,
    Circle,
    Draw,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Arrow, Tool::Circle, Tool::Draw];

    pub fn key(self) -> char {
        match self {
            Tool::Arrow => 'a',
            Tool::Circle => 'c',
            Tool::Draw => 'd',
        }
    }

    /// The tool a letter picks, in either case (Caps Lock may be on).
    pub fn from_key(c: char) -> Option<Tool> {
        Tool::ALL
            .into_iter()
            .find(|t| t.key() == c.to_ascii_lowercase())
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Arrow => "Arrow",
            Tool::Circle => "Circle",
            Tool::Draw => "Draw",
        }
    }
}

/// One mark: in layout coordinates while picking, in the shot's own pixels
/// once it is on the shelf.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Arrow {
        from: (i32, i32),
        to: (i32, i32),
    },
    /// The box that was clicked; the line goes around it.
    Circle {
        at: (i32, i32),
        size: (i32, i32),
    },
    Draw(Vec<(i32, i32)>),
}

impl Mark {
    /// The circle around the box between two corners.
    pub fn circle(a: (i32, i32), b: (i32, i32)) -> Mark {
        let r = Rect::from_corners(a, b);
        Mark::Circle {
            at: (r.x, r.y),
            size: (r.w, r.h),
        }
    }

    /// The mark as a shot of `area` has it: from layout coordinates to the
    /// shot's pixels, `scale` of them to a logical pixel.
    pub fn in_shot(&self, area: &Rect, scale: f64) -> Mark {
        // A point is the middle of its logical pixel.
        let at = |p: &(i32, i32)| {
            let f = |v: i32, o: i32| ((v as f64 - o as f64 + 0.5) * scale).floor() as i32;
            (f(p.0, area.x), f(p.1, area.y))
        };
        let edge = |v: i32, o: i32| ((v as f64 - o as f64) * scale).round() as i32;
        match self {
            Mark::Arrow { from, to } => Mark::Arrow {
                from: at(from),
                to: at(to),
            },
            Mark::Circle { at, size } => Mark::Circle {
                at: (edge(at.0, area.x), edge(at.1, area.y)),
                size: (edge(size.0, 0), edge(size.1, 0)),
            },
            Mark::Draw(points) => Mark::Draw(points.iter().map(at).collect()),
        }
    }
}

type Point = (f64, f64);

/// The lines a mark is drawn with, in its own coordinates, `scale` pixels to
/// a logical one.
pub fn strokes(mark: &Mark, scale: f64) -> Vec<Vec<Point>> {
    let mid = |p: &(i32, i32)| (p.0 as f64 + 0.5, p.1 as f64 + 0.5);
    match mark {
        Mark::Arrow { from, to } => {
            let (a, b) = (mid(from), mid(to));
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = dx.hypot(dy);
            if len < 1.0 {
                return vec![];
            }
            let turn = dy.atan2(dx);
            let head = (HEAD * scale).min(len / 2.0);
            let barb = |side: f64| {
                let t = turn + side * HEAD_ANGLE;
                (b.0 - head * t.cos(), b.1 - head * t.sin())
            };
            vec![vec![a, b], vec![barb(1.0), b, barb(-1.0)]]
        }
        Mark::Circle { at, size } => {
            // Through the box's corners, so it goes around what was
            // clicked and never across it.
            let r = |side: i32| (side as f64 / 2.0 * std::f64::consts::SQRT_2).max(3.0 * scale);
            let (rx, ry) = (r(size.0), r(size.1));
            let x = at.0 as f64 + size.0 as f64 / 2.0;
            let y = at.1 as f64 + size.1 as f64 / 2.0;
            const STEPS: u32 = 120;
            vec![
                (0..=STEPS)
                    .map(|i| {
                        let t = f64::from(i) / f64::from(STEPS) * std::f64::consts::TAU;
                        (x + rx * t.cos(), y + ry * t.sin())
                    })
                    .collect(),
            ]
        }
        Mark::Draw(points) => {
            let p: Vec<Point> = points.iter().map(mid).collect();
            let (Some(first), Some(last)) = (p.first(), p.last()) else {
                return vec![];
            };
            // A curve through the middles of the steps, each point pulling
            // on it: the hand's line without the mouse's corners.
            let mut line = vec![*first];
            for w in p.windows(2).skip(1).zip(p.windows(2)) {
                let (next, prev) = w;
                let half = |s: &[Point]| ((s[0].0 + s[1].0) / 2.0, (s[0].1 + s[1].1) / 2.0);
                let (a, c, b) = (*line.last().unwrap_or(first), prev[1], half(next));
                const STEPS: u32 = 6;
                for i in 1..=STEPS {
                    let t = f64::from(i) / f64::from(STEPS);
                    let mix = |a: f64, c: f64, b: f64| {
                        (1.0 - t) * (1.0 - t) * a + 2.0 * (1.0 - t) * t * c + t * t * b
                    };
                    line.push((mix(a.0, c.0, b.0), mix(a.1, c.1, b.1)));
                }
            }
            line.push(*last);
            vec![line]
        }
    }
}

/// Draws marks (in the picture's pixels) into it, cut to its edges.
pub fn paint(img: &mut Image, marks: &[Mark], ink: Rgb, scale: f64) {
    for m in marks {
        let lines = strokes(m, scale);
        let (edge, width) = (EDGE_WIDTH * scale / 2.0, WIDTH * scale / 2.0);
        let Some(mut cover) = Cover::new(img, &lines, edge + 1.0) else {
            continue;
        };
        for l in &lines {
            for s in l.windows(2) {
                cover.line(s[0], s[1], edge + 1.0);
            }
        }
        cover.ink(img, edge, EDGE, EDGE_ALPHA);
        cover.ink(img, width, ink, 1.0);
    }
}

/// How far each pixel around a mark is from its lines.
struct Cover {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    far: Vec<f32>,
}

impl Cover {
    /// The part of the picture the lines can touch, or none of it.
    fn new(img: &Image, lines: &[Vec<Point>], reach: f64) -> Option<Cover> {
        let points = || lines.iter().flatten();
        let span = |of: fn(&Point) -> f64, max: u32| {
            let lo = points().map(of).fold(f64::INFINITY, f64::min) - reach;
            let hi = points().map(of).fold(f64::NEG_INFINITY, f64::max) + reach;
            let lo = lo.floor().clamp(0.0, f64::from(max)) as usize;
            let hi = hi.ceil().clamp(0.0, f64::from(max)) as usize;
            (hi > lo).then(|| (lo, hi - lo))
        };
        let (x, w) = span(|p| p.0, img.width)?;
        let (y, h) = span(|p| p.1, img.height)?;
        Some(Cover {
            x,
            y,
            w,
            h,
            far: vec![f32::INFINITY; w * h],
        })
    }

    fn line(&mut self, a: Point, b: Point, reach: f64) {
        let cells = |lo: f64, hi: f64, at: usize, n: usize| {
            let c = |v: f64| (v - at as f64).clamp(0.0, n as f64) as usize;
            c((lo - reach).floor())..c((hi + reach).ceil())
        };
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        for j in cells(a.1.min(b.1), a.1.max(b.1), self.y, self.h) {
            let py = (self.y + j) as f64 + 0.5;
            for i in cells(a.0.min(b.0), a.0.max(b.0), self.x, self.w) {
                let px = (self.x + i) as f64 + 0.5;
                let t = if len2 > 0.0 {
                    (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let d = (px - a.0 - t * dx).hypot(py - a.1 - t * dy) as f32;
                let cell = &mut self.far[j * self.w + i];
                *cell = cell.min(d);
            }
        }
    }

    /// Colours everything within `half` of a line, its rim blended.
    fn ink(&self, img: &mut Image, half: f64, c: Rgb, alpha: f64) {
        for j in 0..self.h {
            for i in 0..self.w {
                let a = (half + 0.5 - f64::from(self.far[j * self.w + i])).clamp(0.0, 1.0) * alpha;
                if a <= 0.0 {
                    continue;
                }
                let at = ((self.y + j) * img.width as usize + self.x + i) * 3;
                for (v, c) in img.rgb[at..at + 3].iter_mut().zip([c.0, c.1, c.2]) {
                    *v = (f64::from(*v) * (1.0 - a) + f64::from(c) * a).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(w: u32, h: u32) -> Image {
        Image {
            width: w,
            height: h,
            rgb: vec![0x80; (w * h * 3) as usize],
        }
    }

    #[test]
    fn letters_pick_tools() {
        assert_eq!(Tool::from_key('a'), Some(Tool::Arrow));
        assert_eq!(Tool::from_key('C'), Some(Tool::Circle));
        assert_eq!(Tool::from_key('d'), Some(Tool::Draw));
        assert_eq!(Tool::from_key('x'), None);
    }

    #[test]
    fn json_is_what_agents_read() {
        let marks = vec![
            Mark::Arrow {
                from: (1, 2),
                to: (3, 4),
            },
            Mark::circle((10, 10), (19, 14)),
            Mark::Draw(vec![(5, 6), (7, 8)]),
        ];
        let text = serde_json::to_string(&marks).unwrap();
        assert_eq!(
            text,
            r#"[{"arrow":{"from":[1,2],"to":[3,4]}},{"circle":{"at":[10,10],"size":[10,5]}},{"draw":[[5,6],[7,8]]}]"#
        );
        assert_eq!(serde_json::from_str::<Vec<Mark>>(&text).unwrap(), marks);
    }

    #[test]
    fn a_mark_moves_into_the_shots_pixels() {
        let area = Rect::new(2000, 100, 300, 200);
        let m = Mark::Arrow {
            from: (2000, 100),
            to: (2299, 299),
        };
        assert_eq!(
            m.in_shot(&area, 2.0),
            Mark::Arrow {
                from: (1, 1),
                to: (599, 399)
            }
        );
        let c = Mark::circle((2010, 110), (2029, 119));
        assert_eq!(
            c.in_shot(&area, 1.5),
            Mark::Circle {
                at: (15, 15),
                size: (30, 15)
            }
        );
    }

    #[test]
    fn an_arrow_is_inked_along_its_line_and_at_its_head() {
        let mut img = grey(200, 100);
        let m = Mark::Arrow {
            from: (20, 50),
            to: (160, 50),
        };
        paint(&mut img, &[m], INK, 1.0);
        assert_eq!(img.pixel(80, 50), Some(INK));
        assert_eq!(img.pixel(160, 50), Some(INK));
        // The barbs open back from the tip, on both sides.
        assert_eq!(img.pixel(145, 42), Some(INK));
        assert_eq!(img.pixel(145, 58), Some(INK));
        // A dark edge, then the untouched picture.
        let edge = img.pixel(80, 53).unwrap();
        assert!(edge.0 < 0x80, "{edge:?}");
        assert_eq!(img.pixel(80, 60), Some((0x80, 0x80, 0x80)));
        assert_eq!(img.pixel(5, 50), Some((0x80, 0x80, 0x80)));
    }

    #[test]
    fn a_circle_goes_around_the_box_not_through_it() {
        let mut img = grey(200, 200);
        paint(&mut img, &[Mark::circle((60, 80), (139, 119))], INK, 1.0);
        let inked = |x, y| img.pixel(x, y) == Some(INK);
        assert!((0..200).any(|x| inked(x, 100)));
        for x in 66..134 {
            for y in 86..114 {
                assert!(!inked(x, y), "{x},{y} is inside the box");
            }
        }
        // Down the middle: above and below the box.
        assert!((60..80).any(|y| inked(100, y)));
        assert!((120..140).any(|y| inked(100, y)));
    }

    #[test]
    fn a_line_starts_and_ends_where_the_pen_did() {
        let m = Mark::Draw(vec![(10, 10), (40, 12), (60, 40), (20, 60)]);
        let line = &strokes(&m, 1.0)[0];
        assert_eq!(line.first(), Some(&(10.5, 10.5)));
        assert_eq!(line.last(), Some(&(20.5, 60.5)));
        let mut img = grey(80, 80);
        paint(&mut img, &[m], INK, 1.0);
        assert_eq!(img.pixel(10, 10), Some(INK));
        assert_eq!(img.pixel(20, 60), Some(INK));
    }

    #[test]
    fn marks_past_the_edge_are_cut_and_empty_ones_draw_nothing() {
        let mut img = grey(50, 50);
        let far = i32::MAX;
        paint(
            &mut img,
            &[
                Mark::Draw(vec![]),
                Mark::Arrow {
                    from: (far, far),
                    to: (far, far - 9),
                },
                Mark::Circle {
                    at: (-500, -500),
                    size: (10, 10),
                },
            ],
            INK,
            1.0,
        );
        assert_eq!(img, grey(50, 50));
        paint(
            &mut img,
            &[Mark::Arrow {
                from: (-100, 25),
                to: (500, 25),
            }],
            INK,
            2.0,
        );
        assert_eq!(img.pixel(0, 25), Some(INK));
        assert_eq!(img.pixel(49, 25), Some(INK));
    }
}
