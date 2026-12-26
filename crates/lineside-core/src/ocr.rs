//! Reading the text in a picture: what Lineside hands tesseract and what it
//! keeps of the answer. Running tesseract is the daemon's; this is the
//! pixels and the text.
//!
//! Tesseract reads dark text on a light page best, at a decent size. A
//! terminal is the opposite (small light text on dark), so a picture is
//! made gray, turned over when it is mostly dark, scaled up when small and
//! given a white margin.

use crate::frame::Image;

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
}
