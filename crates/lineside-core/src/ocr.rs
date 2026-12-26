//! Reading the text in a picture: what Lineside hands tesseract and what it
//! keeps of the answer. Running tesseract is the daemon's; this is the
//! pixels and the text.
//!
//! Tesseract reads dark text on a light page best, at a decent size. A
//! terminal is the opposite (small light text on dark), so a picture is
//! made gray, turned over when it is mostly dark, scaled up when small and
//! given a white margin.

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
/// three times, middling ones twice, whole windows not at all.
pub fn factor(width: u32, height: u32) -> u32 {
    (1600 / width.max(height).max(1)).clamp(1, 3)
}

/// The picture as tesseract reads it best: gray, dark text on light, larger
/// when small, with a white margin.
pub fn prep(img: &Image) -> Gray {
    let (w, h) = (img.width.max(1), img.height.max(1));
    let mut gray: Vec<u8> = img
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|[r, g, b]| ((*r as u32 * 299 + *g as u32 * 587 + *b as u32 * 114) / 1000) as u8)
        .collect();
    gray.resize((w * h) as usize, 255);
    let mean = gray.iter().map(|g| *g as u64).sum::<u64>() / gray.len().max(1) as u64;
    if mean < 128 {
        for g in &mut gray {
            *g = 255 - *g;
        }
    }
    let f = factor(w, h);
    let (sw, sh) = (w * f, h * f);
    let margin = 10 * f;
    let (ow, oh) = (sw + 2 * margin, sh + 2 * margin);
    let mut px = vec![255u8; (ow * oh) as usize];
    if f == 1 {
        let (wu, owu, mu) = (w as usize, ow as usize, margin as usize);
        for y in 0..h as usize {
            let dst = (y + mu) * owu + mu;
            let src = y * wu;
            px[dst..dst + wu].copy_from_slice(&gray[src..src + wu]);
        }
    } else {
        for y in 0..sh {
            // Bilinear: smooth edges read better than blocky ones.
            let fy = ((y as f64 + 0.5) / f as f64 - 0.5).max(0.0);
            let y0 = (fy as u32).min(h - 1);
            let y1 = (y0 + 1).min(h - 1);
            let ty = fy - y0 as f64;
            for x in 0..sw {
                let fx = ((x as f64 + 0.5) / f as f64 - 0.5).max(0.0);
                let x0 = (fx as u32).min(w - 1);
                let x1 = (x0 + 1).min(w - 1);
                let tx = fx - x0 as f64;
                let at = |x: u32, y: u32| gray[(y * w + x) as usize] as f64;
                let v = at(x0, y0) * (1.0 - tx) * (1.0 - ty)
                    + at(x1, y0) * tx * (1.0 - ty)
                    + at(x0, y1) * (1.0 - tx) * ty
                    + at(x1, y1) * tx * ty;
                px[((y + margin) * ow + x + margin) as usize] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Gray {
        width: ow,
        height: oh,
        px,
    }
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

/// Parses `tesseract stdin stdout tsv` output, mapping bounding boxes from
/// [`prep`]'s upscaled, padded coordinates back to original image pixels, and
/// reconstructs the tidied text. Returns `None` when the TSV header is absent.
pub fn parse_tsv_strict(tsv: &str, orig_w: u32, orig_h: u32) -> Option<(String, Vec<Word>)> {
    let mut lines = tsv.lines();
    let header = lines.next()?;
    if !header.starts_with("level\t") {
        return None;
    }
    let ow = orig_w.max(1);
    let oh = orig_h.max(1);
    let f = factor(ow, oh);
    let margin = (10 * f) as i32;

    let mut words = Vec::new();
    let mut text = String::new();
    let mut last_par: Option<(&str, &str, &str)> = None;
    let mut last_line: Option<(&str, &str, &str, &str)> = None;

    for row in lines {
        let mut fields = row.splitn(12, '\t');
        let (
            Some(level),
            Some(page),
            Some(block),
            Some(par),
            Some(line),
            Some(_word_num),
            Some(left),
            Some(top),
            Some(width),
            Some(height),
            Some(_conf),
            Some(raw_text),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            continue;
        };
        if level != "5" {
            continue;
        }
        let word = raw_text.trim();
        if word.is_empty() {
            continue;
        }
        let (Ok(left), Ok(top), Ok(width), Ok(height)) = (
            left.parse::<i32>(),
            top.parse::<i32>(),
            width.parse::<i32>(),
            height.parse::<i32>(),
        ) else {
            continue;
        };
        let par_key = (page, block, par);
        let line_key = (page, block, par, line);
        if !text.is_empty() {
            if last_par != Some(par_key) {
                text.push_str("\n\n");
            } else if last_line != Some(line_key) {
                text.push('\n');
            } else {
                text.push(' ');
            }
        }
        text.push_str(word);
        last_par = Some(par_key);
        last_line = Some(line_key);

        if width <= 0 || height <= 0 {
            continue;
        }
        let x0 = ((left.saturating_sub(margin)).max(0) as u32 / f).min(orig_w);
        let y0 = ((top.saturating_sub(margin)).max(0) as u32 / f).min(orig_h);
        let x1 = ((left.saturating_add(width).saturating_sub(margin)).max(0) as u32)
            .div_ceil(f)
            .min(orig_w);
        let y1 = ((top.saturating_add(height).saturating_sub(margin)).max(0) as u32)
            .div_ceil(f)
            .min(orig_h);
        if x1 > x0 && y1 > y0 {
            words.push(Word {
                text: word.to_string(),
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
    Some((tidy(&text), words))
}

/// Parses `tesseract stdin stdout tsv` output, falling back to plain tidied
/// text when the input lacks a TSV header.
pub fn parse_tsv(tsv: &str, orig_w: u32, orig_h: u32) -> (String, Vec<Word>) {
    parse_tsv_strict(tsv, orig_w, orig_h).unwrap_or_else(|| (tidy(tsv), vec![]))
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

    #[test]
    fn small_crops_grow_and_windows_do_not() {
        assert_eq!(factor(300, 30), 3);
        assert_eq!(factor(700, 400), 2);
        assert_eq!(factor(1139, 972), 1);
        assert_eq!(factor(0, 0), 3);
    }

    #[test]
    fn dark_pictures_turn_over_and_get_a_margin() {
        // A dark terminal with one light pixel.
        let mut t = img(4, 2, 30);
        t.rgb[0..3].copy_from_slice(&[220, 220, 220]);
        let g = prep(&t);
        let f = factor(4, 2);
        assert_eq!((g.width, g.height), (4 * f + 20 * f, 2 * f + 20 * f));
        let m = 10 * f;
        // The margin is white, the background now light, the text dark.
        assert_eq!(g.px[0], 255);
        assert_eq!(
            g.px[((m + 2 * f - 1) * g.width + m + 4 * f - 1) as usize],
            225
        );
        assert!(g.px[(m * g.width + m) as usize] < 60);
        // A light page stays as it is.
        let p = prep(&img(4, 2, 240));
        assert_eq!(p.px[(m * p.width + m) as usize], 240);
    }

    #[test]
    fn scale_one_fast_path_copies_rows_with_margin() {
        let (w, h) = (1600u32, 4u32);
        let mut t = img(w, h, 200);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let v = ((x + y * 7) % 256) as u8;
                // Keep mean >= 128 so inversion stays off.
                let v = 128 + (v / 2);
                t.rgb[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
        assert_eq!(factor(w, h), 1);
        let g = prep(&t);
        assert_eq!((g.width, g.height), (w + 20, h + 20));
        assert_eq!(g.px[0], 255);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let expected = t.rgb[i];
                let got = g.px[((y + 10) * g.width + x + 10) as usize];
                assert_eq!(got, expected);
            }
        }
        assert_eq!(g.px[((h + 10) * g.width + 10) as usize], 255);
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
    fn parses_tsv_boxes_at_every_scale_and_falls_back() {
        let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n";
        // Scale 1 (1600x900, margin=10)
        let tsv1 = format!(
            "{header}\
             1\t1\t0\t0\t0\t0\t0\t0\t1620\t920\t-1\t\n\
             5\t1\t1\t1\t1\t1\t30\t40\t100\t20\t95.0\texport\n\
             5\t1\t1\t1\t1\t2\t140\t40\t200\t20\t90.0\tTOKEN=abc\n\
             5\t1\t1\t1\t2\t1\t30\t70\t60\t20\t95.0\tnext\n\
             5\t1\t2\t1\t1\t1\t30\t120\t50\t20\t95.0\tpara\n"
        );
        let (text, words) = parse_tsv(&tsv1, 1600, 900);
        assert_eq!(text, "export TOKEN=abc\nnext\n\npara");
        assert_eq!(words.len(), 4);
        assert_eq!(
            words[0],
            Word {
                text: "export".into(),
                x: 20,
                y: 30,
                w: 100,
                h: 20,
                block: 1,
                par: 1,
                line: 1,
            }
        );

        // Scale 2 (700x400, margin=20) with rounding outward via div_ceil.
        let tsv2 = format!("{header}5\t1\t1\t1\t1\t1\t41\t30\t11\t9\t90.0\tsecret\n");
        let (_, w2) = parse_tsv(&tsv2, 700, 400);
        assert_eq!(
            w2[0],
            Word {
                text: "secret".into(),
                x: 10,
                y: 5,
                w: 6,
                h: 5,
                block: 1,
                par: 1,
                line: 1,
            }
        );

        // Scale 3 (300x30, margin=30) clamped to original bounds.
        let tsv3 = format!("{header}5\t1\t1\t1\t1\t1\t25\t33\t950\t20\t90.0\twide\n");
        let (_, w3) = parse_tsv(&tsv3, 300, 30);
        assert_eq!(
            w3[0],
            Word {
                text: "wide".into(),
                x: 0,
                y: 1,
                w: 300,
                h: 7,
                block: 1,
                par: 1,
                line: 1,
            }
        );

        // Plain non-TSV fallback and strict rejection.
        assert!(parse_tsv_strict("hello  \n\n\nworld\n", 400, 200).is_none());
        let (plain, pw) = parse_tsv("hello  \n\n\nworld\n", 400, 200);
        assert_eq!(plain, "hello\n\nworld");
        assert!(pw.is_empty());
    }
}
