//! Reading the text in a picture: what Lineside hands tesseract and what it
//! keeps of the answer. Running tesseract is the daemon's; this is the
//! pixels and the text.
//!
//! Tesseract reads dark text on a light page best, at a decent size. A
//! terminal is the opposite (small light text on dark), so a picture is
//! made gray, turned over where it is dark, scaled up at least twice and
//! given a white margin.
//!
//! A big picture is read in overlapping strips ([`strips`]), side by side.
//! A strip that shows both a dark and a light window is read both ways up,
//! each time without the part it does not suit: tesseract decides what is
//! ink for the whole page, and given both it reads only one of them.
//! [`merge`] keeps each word from the reading that suits it.

use crate::frame::Image;
use serde::{Deserialize, Serialize};

/// A word recognized by tesseract, mapped back to original image pixels, with
/// its TSV reading-order line coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    #[serde(default)]
    pub block: u32,
    #[serde(default)]
    pub par: u32,
    #[serde(default)]
    pub line: u32,
}

/// A gray picture, one byte a pixel.
#[derive(Debug, Clone, PartialEq)]
pub struct Gray {
    pub width: u32,
    pub height: u32,
    pub px: Vec<u8>,
}

/// How much a picture is scaled up: small crops (a line or two of text)
/// three times, everything else twice. Never less: 11 px terminal text read
/// at its own size is misread, and a misread token goes out unredacted.
pub fn factor(width: u32, height: u32) -> u32 {
    (1600 / width.max(height).max(1)).clamp(2, 3)
}

/// The white margin around a prepared picture, in original pixels.
const MARGIN: u32 = 10;
/// Rows a strip reads past its own on each side, so a line of text on a
/// seam is whole in one of the two.
const OVERLAP: u32 = 48;
/// A strip has at least this many rows of its own.
const MIN_ROWS: u32 = 240;
/// The side of the squares a strip's dark and light parts are counted in.
const CELL: u32 = 32;
/// A second reading is worth it for this many squares, about a tooltip.
const PATCH: usize = 4;

/// One reading tesseract is asked for: rows of the picture, one way up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strip {
    /// The first row read, and how many.
    pub top: u32,
    pub rows: u32,
    /// The rows whose words this strip answers for.
    pub own: (u32, u32),
    /// Turned over, for light text on dark.
    pub invert: bool,
    /// The strip has both, and another reading is for the rest of it.
    pub part: bool,
}

/// The picture in gray, one byte a pixel.
pub fn gray(img: &Image) -> Gray {
    let (width, height) = (img.width.max(1), img.height.max(1));
    let mut px: Vec<u8> = img
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|[r, g, b]| ((*r as u32 * 299 + *g as u32 * 587 + *b as u32 * 114) / 1000) as u8)
        .collect();
    px.resize(width as usize * height as usize, 255);
    Gray { width, height, px }
}

fn mean(g: &Gray, x: u32, y: u32, w: u32, h: u32) -> u32 {
    let (x1, y1) = ((x + w).min(g.width), (y + h).min(g.height));
    let (x, y) = (x.min(x1), y.min(y1));
    let n = (x1 - x) as u64 * (y1 - y) as u64;
    let sum: u64 = (y..y1)
        .map(|r| {
            let at = r as usize * g.width as usize;
            g.px[at + x as usize..at + x1 as usize]
                .iter()
                .map(|p| *p as u64)
                .sum::<u64>()
        })
        .sum();
    (sum / n.max(1)) as u32
}

/// Which squares of some rows are dark, row by row, and how many are in one.
fn dark_cells(g: &Gray, top: u32, rows: u32) -> (usize, Vec<bool>) {
    let mut out = vec![];
    for y in (top..top + rows).step_by(CELL as usize) {
        for x in (0..g.width).step_by(CELL as usize) {
            out.push(mean(g, x, y, CELL, CELL.min(top + rows - y)) < 128);
        }
    }
    (g.width.div_ceil(CELL) as usize, out)
}

/// How to read a picture in at most `most` strips, top to bottom. The
/// reading that suits most of a strip comes first; one that suits the rest
/// follows when the strip has a fair part of both.
pub fn strips(g: &Gray, most: u32) -> Vec<Strip> {
    let n = (g.height / MIN_ROWS).clamp(1, most.max(1));
    let mut out = vec![];
    for i in 0..n {
        let own = (
            (g.height as u64 * i as u64 / n as u64) as u32,
            (g.height as u64 * (i as u64 + 1) / n as u64) as u32,
        );
        let top = own.0.saturating_sub(OVERLAP);
        let rows = (own.1 + OVERLAP).min(g.height) - top;
        let (_, cells) = dark_cells(g, top, rows);
        let dark = cells.iter().filter(|d| **d).count();
        let light = cells.len() - dark;
        let invert = dark > light;
        let part = dark.min(light) >= PATCH;
        let strip = |invert| Strip {
            top,
            rows,
            own,
            invert,
            part,
        };
        out.push(strip(invert));
        if part {
            out.push(strip(!invert));
        }
    }
    out
}

/// The rows of a strip, blank where another reading suits them. A square is
/// kept when any next to it suits this one, so text on an edge between a
/// dark and a light window stays whole.
fn suited(g: &Gray, s: &Strip) -> Vec<u8> {
    let w = g.width as usize;
    let first = s.top as usize * w;
    let mut px = g.px[first..first + w * s.rows as usize].to_vec();
    if !s.part {
        return px;
    }
    let (cols, dark) = dark_cells(g, s.top, s.rows);
    let blank = if s.invert { 0 } else { 255 };
    let size = CELL as usize;
    let lines = dark.len() / cols;
    for (i, _) in dark.iter().enumerate() {
        let (cx, cy) = (i % cols, i / cols);
        let suits = (cy.saturating_sub(1)..(cy + 2).min(lines)).any(|y| {
            (cx.saturating_sub(1)..(cx + 2).min(cols)).any(|x| dark[y * cols + x] == s.invert)
        });
        if suits {
            continue;
        }
        for y in cy * size..((cy + 1) * size).min(s.rows as usize) {
            px[y * w + cx * size..y * w + ((cx + 1) * size).min(w)].fill(blank);
        }
    }
    px
}

/// A strip as tesseract reads it best: dark text on light, larger, with a
/// white margin.
pub fn prep(g: &Gray, s: &Strip) -> Gray {
    let f = factor(g.width, g.height) as usize;
    let (w, h) = (g.width as usize, s.rows as usize);
    let margin = MARGIN as usize * f;
    let (ow, oh) = (w * f + 2 * margin, h * f + 2 * margin);
    let mut px = vec![255u8; ow * oh];
    let flip = if s.invert { 255u8 } else { 0 };
    let src = suited(g, s);
    // Bilinear: smooth edges read better than blocky ones. Each output
    // pixel sits between two source ones, at a weight in 1/(2f)ths.
    let steps = 2 * f as u32;
    let axis = |n: usize| -> Vec<(usize, usize, u32)> {
        (0..n * f)
            .map(|o| {
                let at = (2 * o + 1).saturating_sub(f);
                let i = (at / (2 * f)).min(n - 1);
                let part = if i + 1 < n { (at % (2 * f)) as u32 } else { 0 };
                (i, (i + 1).min(n - 1), part)
            })
            .collect()
    };
    let (xs, ys) = (axis(w), axis(h));
    for (y, (y0, y1, ty)) in ys.into_iter().enumerate() {
        let (above, below) = (&src[y0 * w..(y0 + 1) * w], &src[y1 * w..(y1 + 1) * w]);
        let at = (y + margin) * ow + margin;
        for (out, (x0, x1, tx)) in px[at..at + w * f].iter_mut().zip(&xs) {
            let row = |r: &[u8]| r[*x0] as u32 * (steps - tx) + r[*x1] as u32 * tx;
            let v = row(above) * (steps - ty) + row(below) * ty;
            *out = ((v + steps * steps / 2) / (steps * steps)) as u8 ^ flip;
        }
    }
    Gray {
        width: ow as u32,
        height: oh as u32,
        px,
    }
}

/// The words of every strip as one picture's, in reading order, and their
/// text. A strip answers for the words whose middle is on its own rows. Of
/// two readings of one strip, a word comes from the one that suits what is
/// under it; the other only adds what that one has not seen.
pub fn merge(g: &Gray, read: Vec<(Strip, Vec<Word>)>) -> (String, Vec<Word>) {
    let mut out: Vec<Word> = vec![];
    let mut blocks = 0;
    let mut i = 0;
    while i < read.len() {
        let own = read[i].0.own;
        let same = read[i..].iter().take_while(|(s, _)| s.own == own).count();
        let mut left: Vec<(bool, u32, &Word)> = vec![];
        for (s, words) in &read[i..i + same] {
            let base = blocks;
            for w in words {
                blocks = blocks.max(base + w.block + 1);
                let middle = w.y + w.h / 2;
                if middle >= own.0 && middle < own.1 {
                    let suits =
                        same == 1 || (mean(g, w.x, w.y, w.w.max(1), w.h.max(1)) < 128) == s.invert;
                    left.push((suits, base, w));
                }
            }
        }
        let first = out.len();
        for wanted in [true, false] {
            for (_, base, w) in left.iter().filter(|(suits, ..)| *suits == wanted) {
                let seen = !wanted && out[first..].iter().any(|o| covers(o, w) || covers(w, o));
                if !seen {
                    out.push(Word {
                        block: base + w.block,
                        ..(*w).clone()
                    });
                }
            }
        }
        i += same;
    }
    (text_of(&out), out)
}

/// Whether the middle of `b` is inside `a`.
fn covers(a: &Word, b: &Word) -> bool {
    let (x, y) = (b.x + b.w / 2, b.y + b.h / 2);
    x >= a.x && x < a.x + a.w.max(1) && y >= a.y && y < a.y + a.h.max(1)
}

/// The words as text: a line for each line, a blank one between paragraphs.
fn text_of(words: &[Word]) -> String {
    let mut text = String::new();
    let mut last: Option<&Word> = None;
    for w in words {
        if let Some(l) = last {
            text.push_str(if (l.block, l.par) != (w.block, w.par) {
                "\n\n"
            } else if l.line != w.line {
                "\n"
            } else {
                " "
            });
        }
        text.push_str(&w.text);
        last = Some(w);
    }
    tidy(&text)
}

/// A binary 8-bit PGM, which tesseract reads from stdin.
pub fn pgm(g: &Gray) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::with_capacity(32 + g.px.len());
    let _ = write!(out, "P5\n{} {}\n255\n", g.width, g.height);
    out.extend_from_slice(&g.px);
    out
}

/// Tesseract's text, tidied: no page breaks or trailing spaces, at most one
/// blank line in a row, nothing around it.
pub fn tidy(text: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in text.replace('\u{c}', "\n").lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

/// Parses `tesseract stdin stdout tsv` output for one strip of a picture
/// `width` by `height`, mapping bounding boxes from [`prep`]'s upscaled,
/// padded coordinates back to the picture's pixels. Returns `None` when the
/// TSV header is absent.
pub fn parse_tsv(tsv: &str, width: u32, height: u32, strip: &Strip) -> Option<Vec<Word>> {
    let mut lines = tsv.lines();
    if !lines.next()?.starts_with("level\t") {
        return None;
    }
    let f = factor(width, height);
    let margin = i64::from(MARGIN * f);
    let mut words = Vec::new();
    for row in lines {
        let fields: Vec<&str> = row.splitn(12, '\t').collect();
        let [
            "5",
            _page,
            block,
            par,
            line,
            _word,
            left,
            top,
            w,
            h,
            _conf,
            text,
        ] = fields[..]
        else {
            continue;
        };
        let text = text.trim();
        let (Ok(left), Ok(top), Ok(w), Ok(h)) = (
            left.parse::<i64>(),
            top.parse::<i64>(),
            w.parse::<i64>(),
            h.parse::<i64>(),
        ) else {
            continue;
        };
        if text.is_empty() || w <= 0 || h <= 0 {
            continue;
        }
        // Rounded outward: a box may cover too much, never too little.
        let low = |v: i64| (v - margin).max(0) as u32 / f;
        let high = |v: i64| ((v - margin).max(0) as u32).div_ceil(f);
        let (x0, x1) = (low(left).min(width), high(left + w).min(width));
        let (y0, y1) = (
            (strip.top + low(top)).min(height),
            (strip.top + high(top + h)).min(height),
        );
        if x1 > x0 && y1 > y0 {
            words.push(Word {
                text: text.to_string(),
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
                block: block.parse().unwrap_or(0),
                par: par.parse().unwrap_or(0),
                line: line.parse().unwrap_or(0),
            });
        }
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32, c: u8) -> Image {
        Image {
            width: w,
            height: h,
            rgb: vec![c; (w * h * 3) as usize],
        }
    }

    fn whole(g: &Gray) -> Strip {
        strips(g, 1).remove(0)
    }

    fn word(text: &str, x: u32, y: u32) -> Word {
        Word {
            text: text.into(),
            x,
            y,
            w: 40,
            h: 12,
            block: 1,
            par: 1,
            line: 1,
        }
    }

    /// 11 px text at its own size was misread and its tokens went out
    /// (2026-12-30), so nothing is read below twice its size.
    #[test]
    fn every_picture_grows() {
        assert_eq!(factor(300, 30), 3);
        assert_eq!(factor(700, 400), 2);
        assert_eq!(factor(5120, 1440), 2);
        assert_eq!(factor(0, 0), 3);
    }

    #[test]
    fn dark_pictures_turn_over_and_get_a_margin() {
        // A dark terminal with one light pixel.
        let mut t = img(4, 2, 30);
        t.rgb[0..3].copy_from_slice(&[220, 220, 220]);
        let g = gray(&t);
        let p = prep(&g, &whole(&g));
        let f = factor(4, 2);
        assert_eq!((p.width, p.height), (4 * f + 20 * f, 2 * f + 20 * f));
        let m = 10 * f;
        // The margin is white, the background now light, the text dark.
        assert_eq!(p.px[0], 255);
        assert_eq!(
            p.px[((m + 2 * f - 1) * p.width + m + 4 * f - 1) as usize],
            225
        );
        assert!(p.px[(m * p.width + m) as usize] < 60);
        // A light page stays as it is.
        let g = gray(&img(4, 2, 240));
        let p = prep(&g, &whole(&g));
        assert_eq!(p.px[(m * p.width + m) as usize], 240);
    }

    #[test]
    fn strips_cover_every_row_once_and_overlap() {
        let g = gray(&img(64, 1440, 20));
        let s = strips(&g, 4);
        assert_eq!(s.len(), 4);
        assert_eq!((s[0].own.0, s[3].own.1), (0, 1440));
        for p in s.windows(2) {
            assert_eq!(p[0].own.1, p[1].own.0);
            assert!(p[0].top + p[0].rows >= p[1].own.0 + OVERLAP);
            assert_eq!(p[1].top, p[1].own.0 - OVERLAP);
        }
        assert_eq!(strips(&gray(&img(64, 100, 20)), 8).len(), 1);
    }

    /// A dark terminal beside a light window lost tokens when the whole
    /// picture was turned one way (2026-12-30).
    #[test]
    fn two_windows_are_read_both_ways_and_each_word_once() {
        let mut t = img(200, 100, 250);
        for y in 0..100 {
            for x in 0..100 {
                let i = ((y * 200 + x) * 3) as usize;
                t.rgb[i..i + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
        let g = gray(&t);
        let s = strips(&g, 1);
        assert_eq!(s.len(), 2);
        let (dark, light) = if s[0].invert { (0, 1) } else { (1, 0) };
        let mut read = vec![(s[0].clone(), vec![]), (s[1].clone(), vec![])];
        read[dark].1 = vec![word("terminal", 10, 10), word("garbled", 120, 10)];
        read[light].1 = vec![
            word("misread", 11, 11),
            word("window", 121, 10),
            word("only-here", 10, 60),
        ];
        let (_, words) = merge(&g, read);
        let mut got: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        got.sort();
        assert_eq!(got, ["only-here", "terminal", "window"]);
    }

    #[test]
    fn a_word_on_a_seam_is_taken_once() {
        let g = gray(&img(64, 480, 250));
        let s = strips(&g, 2);
        let seam = s[0].own.1;
        let read = s
            .into_iter()
            .map(|s| (s, vec![word("seam", 5, seam - 4)]))
            .collect();
        let (text, words) = merge(&g, read);
        assert_eq!((text.as_str(), words.len()), ("seam", 1));
    }

    #[test]
    fn pgm_header() {
        let g = Gray {
            width: 2,
            height: 1,
            px: vec![0, 255],
        };
        assert_eq!(pgm(&g), b"P5\n2 1\n255\n\x00\xff");
    }

    #[test]
    fn tidy_text() {
        assert_eq!(
            tidy("  \ncargo test  \n\n\n\nok \n\u{c}"),
            "cargo test\n\nok"
        );
        assert_eq!(tidy(" \n \u{c}"), "");
    }

    #[test]
    fn parses_tsv_boxes_at_every_scale() {
        let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n";
        let parse = |rows: &str, w: u32, h: u32| {
            let g = gray(&img(w, h, 250));
            let s = whole(&g);
            let words = parse_tsv(&format!("{header}{rows}"), w, h, &s).unwrap();
            merge(&g, vec![(s, words)])
        };
        // Twice the size, margin 20.
        let (text, words) = parse(
            "1\t1\t0\t0\t0\t0\t0\t0\t1440\t840\t-1\t\n\
             5\t1\t1\t1\t1\t1\t60\t80\t200\t40\t95.0\texport\n\
             5\t1\t1\t1\t1\t2\t280\t80\t400\t40\t90.0\tTOKEN=abc\n\
             5\t1\t1\t1\t2\t1\t60\t140\t120\t40\t95.0\tnext\n\
             5\t1\t2\t1\t1\t1\t60\t240\t100\t40\t95.0\tpara\n",
            700,
            400,
        );
        assert_eq!(text, "export TOKEN=abc\nnext\n\npara");
        let at = |w: &Word| (w.x, w.y, w.w, w.h);
        assert_eq!(at(&words[0]), (20, 30, 100, 20));
        // Rounded outward.
        let (_, w) = parse("5\t1\t1\t1\t1\t1\t41\t30\t11\t9\t90.0\tsecret\n", 700, 400);
        assert_eq!(at(&w[0]), (10, 5, 6, 5));
        // Three times (margin 30), cut to the picture.
        let (_, w) = parse("5\t1\t1\t1\t1\t1\t25\t33\t950\t20\t90.0\twide\n", 300, 30);
        assert_eq!(at(&w[0]), (0, 1, 300, 7));
        // A lower strip's words are at their place in the picture.
        let g = gray(&img(700, 480, 250));
        let s = strips(&g, 2).remove(1);
        let rows = format!("{header}5\t1\t1\t1\t1\t1\t20\t120\t40\t20\t90.0\tlow\n");
        let w = parse_tsv(&rows, 700, 480, &s).unwrap();
        assert_eq!(at(&w[0]), (0, s.top + 50, 20, 10));

        assert!(parse_tsv("hello\nworld\n", 400, 200, &whole(&g)).is_none());
    }

    /// Tesseract reads nothing on the smaller side of a page that is dark
    /// and light: eight tokens of a real one went out (2026-12-30).
    #[test]
    fn a_reading_has_only_the_part_it_suits() {
        let mut g = Gray {
            width: 640,
            height: 240,
            px: vec![20; 640 * 240],
        };
        for row in g.px.chunks_mut(640) {
            row[400..].fill(240);
        }
        let read = strips(&g, 1);
        assert_eq!(read.len(), 2);
        assert!(read[0].invert && !read[1].invert);
        for s in &read {
            let p = prep(&g, s);
            let f = factor(g.width, g.height);
            let at = |x: u32| p.px[((100 + MARGIN) * f * p.width + (x + MARGIN) * f) as usize];
            // Its own side, the edge whole, and the far side blank.
            let (own, far) = if s.invert { (100, 600) } else { (600, 100) };
            assert_eq!(at(own), if s.invert { 235 } else { 240 });
            assert_eq!(at(far), 255);
            assert_eq!(at(390) < 128, !s.invert);
            assert_eq!(at(410) < 128, s.invert);
        }
        // An icon is not worth a second reading.
        g.px.fill(20);
        g.px[..32].fill(240);
        assert_eq!(strips(&g, 1).len(), 1);
    }
}
